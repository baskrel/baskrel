use baskrel_access::{
    Access, Actor, Authorized, Challenge, Change, Operation, Permission, Profile, Protection,
    Request, Verifier,
};
use baskrel_access_postgres::Confirmation;
use baskrel_catalog::bundle::DenyAllBundles;
use baskrel_coupons::State as CardState;
use baskrel_coupons::allocation::{
    AllocationError, GiftCardAllocationReceipt, GiftCardAllocationRequest,
    GiftCardAllocationTransition, GiftCardAllocator, GiftCardItemReceipt, GiftCardRefundReceipt,
    GiftCardRefundRequest,
};
use baskrel_coupons::usage::{
    CouponUsageReceipt, CouponUsageRequest, CouponUsageStore, CouponUsageTransition,
    DiscountCandidateSnapshot, RuleSnapshot, TierScheduleStore, UsageError, UsageState,
};
use baskrel_coupons::{Benefit, Context, Rule};
use baskrel_customer_accounts_postgres as accounts;
use baskrel_evidence_postgres as evidence;
use baskrel_inventory::ReturnDisposition;
use baskrel_inventory_postgres::{self as stock, Key as StockKey};
use baskrel_orders::{Balance as OrderBalance, Order, Reason, Stamp, Status as OrderStatus};
use baskrel_orders_postgres::{self as orders, Currency, LineMetadata};
use baskrel_pos::authority::{
    OperatorShift, PosCommand, PosCommandEffect, PosPermission, PosReturnDisposition,
};
use baskrel_pos::basket::{
    BasketLine, BasketLineKind, CounterBasket, DiscountTarget, ManualDiscountOverride, quote_basket,
};
use baskrel_pos::session::{CashMovement, CashMovementKind, PostCloseVariance, RegisterConfig};
use baskrel_pos::tender::{
    CashRoundingPolicy, TenderCatalog, TenderKind, TenderReclassification, TenderSpec,
    TenderSplitEntry,
};
use baskrel_pos_postgres::authority::{DurablePosCommand, DurablePosPermission};
use baskrel_pos_postgres::baskets::{
    discard_basket, list_parked_baskets, load_basket, park_basket, resume_basket, save_basket,
};
use baskrel_pos_postgres::checkout::commit_customer_sale;
use baskrel_pos_postgres::checkout::{
    AbortPartialRequest, CapturedRefundId, CommitSaleRequest, CompletePartialRequest,
    CouponCommitSpec, PosReturnRequest, ReclassifyRequest, SaleState, ShortfallOverride, StockLine,
    abort_partial_sale, commit_sale, complete_partial_sale, reclassify_tender, return_pos_line,
};
use baskrel_pos_postgres::customers::{Contact, create_customer, lookup_customers};
use baskrel_pos_postgres::reconcile::{
    ArchiveZCloseRequest, PrepareZCloseRequest, append_variance_evidence, archive_z_close,
    build_reconciliation, prepare_z_close,
};
use baskrel_pos_postgres::sessions::{
    CashMovementRequest, CloseSessionRequest, OpenSessionRequest, close_session, load_session,
    open_session, record_cash_movement, record_post_close_variance, record_shift_end,
    record_shift_start, register_device,
};
use baskrel_pos_postgres::{Error, migrate};
use baskrel_postgres::transaction;
use baskrel_reports::close::{DailyCompletionSummary, ReconciliationStatus, TenderBucketTotal};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{ExactAmount, Money, Quantity};
use sqlx::{Connection, PgConnection, Postgres, Transaction};
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cad;

impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

fn rate_hst() -> [Rate; 1] {
    [Rate {
        revision_id: 101,
        code: None,
        ppm: 150_000,
        compound: false,
    }]
}

fn tender_catalog() -> TenderCatalog {
    TenderCatalog::new(vec![
        TenderSpec {
            code: "cash".into(),
            kind: TenderKind::Cash,
            label: "Cash".into(),
            accepts_change: true,
            cash_rounding_eligible: true,
            reclassifiable: true,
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
            code: "gift_card".into(),
            kind: TenderKind::GiftCard,
            label: "Gift Card".into(),
            accepts_change: false,
            cash_rounding_eligible: false,
            reclassifiable: false,
            refund_priority: 30,
            enabled: true,
        },
    ])
    .unwrap()
}

fn register_cfg(store: u64, register_id: u64) -> RegisterConfig {
    RegisterConfig {
        store,
        register_id,
        location_id: 1,
        code: format!("reg-{register_id}"),
        label: format!("Register {register_id}"),
        currency: *b"CAD",
    }
}

fn digest(tag: u8) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[0] = tag;
    out[31] = tag;
    out
}

async fn db_now_ms(db: &mut PgConnection) -> i64 {
    sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
        .fetch_one(db)
        .await
        .unwrap()
}

async fn connect_all() -> PgConnection {
    static INIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = INIT.lock().await;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    orders::migrate(&mut db).await.unwrap();
    stock::migrate(&mut db).await.unwrap();
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    evidence::migrate(&mut db).await.unwrap();
    baskrel_access_postgres::migrate(&mut db).await.unwrap();
    migrate(&mut db).await.unwrap();
    setup_fake_tables(&mut db).await;
    db
}

async fn setup_fake_tables(db: &mut PgConnection) {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS pos_test_coupon_usage (
            store_id bigint NOT NULL,
            order_id bigint NOT NULL,
            coupon_id bigint NOT NULL,
            customer_id bigint,
            expected_rule_revision bigint,
            state text NOT NULL CHECK (state IN ('reserved', 'committed', 'released')),
            reserve_key text NOT NULL,
            transition_key text,
            PRIMARY KEY (store_id, order_id)
        )",
    )
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS pos_test_gift_cards (
            card_id bigint NOT NULL,
            store_id bigint NOT NULL,
            digest bytea PRIMARY KEY,
            currency char(3) NOT NULL,
            balance_minor bigint NOT NULL CHECK (balance_minor >= 0),
            held_minor bigint NOT NULL CHECK (held_minor >= 0 AND held_minor <= balance_minor)
        )",
    )
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS pos_test_gc_allocs (
            store_id bigint NOT NULL,
            order_id bigint NOT NULL,
            digest bytea NOT NULL,
            card_id bigint NOT NULL,
            amount_minor bigint NOT NULL,
            state text NOT NULL CHECK (state IN ('held', 'captured', 'released')),
            refunded_minor bigint NOT NULL DEFAULT 0,
            reserve_key text NOT NULL,
            PRIMARY KEY (store_id, order_id, digest)
        )",
    )
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS pos_test_gc_refunds (
            store_id bigint NOT NULL,
            order_id bigint NOT NULL,
            digest bytea NOT NULL,
            refund_id numeric(20,0) NOT NULL,
            amount_minor bigint NOT NULL,
            PRIMARY KEY (store_id, refund_id)
        )",
    )
    .execute(&mut *db)
    .await
    .unwrap();
}

type CouponRuleMap =
    Arc<std::sync::Mutex<std::collections::BTreeMap<(u64, u64), RuleSnapshot<[u8; 3]>>>>;

#[derive(Clone, Default)]
struct FakeCouponUsage {
    calls: Arc<AtomicUsize>,
    force_reserve_replayed: Arc<AtomicBool>,
    rules: CouponRuleMap,
}

impl FakeCouponUsage {
    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn register_rule(&self, store: u64, rule: &Rule<Cad>, revision: u64, active: bool) {
        let map_money = |m: Money<Cad>| Money::from_minor(m.minor, *b"CAD");
        let benefit = match rule.benefit {
            Benefit::Percent(bps) => Benefit::Percent(bps),
            Benefit::FixedCart(m) => Benefit::FixedCart(map_money(m)),
            Benefit::FixedProduct(m) => Benefit::FixedProduct(map_money(m)),
            Benefit::StoreCredit => Benefit::StoreCredit,
        };
        let mapped = Rule {
            id: rule.id,
            currency: *b"CAD",
            benefit,
            minimum: rule.minimum.map(map_money),
            maximum: rule.maximum.map(map_money),
            cap: rule.cap.map(map_money),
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
        };
        self.rules.lock().unwrap().insert(
            (store, rule.id),
            RuleSnapshot {
                rule: mapped,
                revision,
                active,
            },
        );
    }
}

impl<'t> CouponUsageStore<Transaction<'t, Postgres>> for FakeCouponUsage {
    async fn reserve_usage(
        &self,
        tx: &mut Transaction<'t, Postgres>,
        request: &CouponUsageRequest,
    ) -> Result<CouponUsageReceipt, UsageError> {
        request.validate()?;
        self.calls.fetch_add(1, Ordering::SeqCst);
        type UsageRow = (i64, Option<i64>, Option<i64>, String, String);
        let existing: Option<UsageRow> = sqlx::query_as(
            "SELECT coupon_id, customer_id, expected_rule_revision, state, reserve_key
             FROM pos_test_coupon_usage WHERE store_id = $1 AND order_id = $2 FOR UPDATE",
        )
        .bind(request.store as i64)
        .bind(request.order_id as i64)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| UsageError::Storage(e.to_string()))?;
        let req_customer = request.customer_id.map(|v| v as i64);
        let req_rev = request.expected_rule_revision.map(|v| v as i64);
        if let Some((coupon_id, customer_id, expected_rule_revision, state, key)) = existing {
            if coupon_id != request.coupon_id as i64
                || customer_id != req_customer
                || expected_rule_revision != req_rev
                || key != request.request_key
            {
                return Err(UsageError::Conflict);
            }
            let st = match state.as_str() {
                "reserved" => UsageState::Reserved,
                "committed" => UsageState::Committed,
                "released" => UsageState::Released,
                _ => return Err(UsageError::Conflict),
            };
            let replayed = !self.force_reserve_replayed.load(Ordering::SeqCst);
            return Ok(CouponUsageReceipt {
                coupon_id: request.coupon_id,
                state: st,
                replayed,
            });
        }
        sqlx::query(
            "INSERT INTO pos_test_coupon_usage
             (store_id, order_id, coupon_id, customer_id, expected_rule_revision, state, reserve_key)
             VALUES ($1, $2, $3, $4, $5, 'reserved', $6)",
        )
        .bind(request.store as i64)
        .bind(request.order_id as i64)
        .bind(request.coupon_id as i64)
        .bind(req_customer)
        .bind(req_rev)
        .bind(&request.request_key)
        .execute(&mut **tx)
        .await
        .map_err(|e| UsageError::Storage(e.to_string()))?;
        Ok(CouponUsageReceipt {
            coupon_id: request.coupon_id,
            state: UsageState::Reserved,
            replayed: self.force_reserve_replayed.load(Ordering::SeqCst),
        })
    }

    async fn commit_usage(
        &self,
        tx: &mut Transaction<'t, Postgres>,
        transition: &CouponUsageTransition,
    ) -> Result<CouponUsageReceipt, UsageError> {
        transition.validate()?;
        self.calls.fetch_add(1, Ordering::SeqCst);
        let row: Option<(i64, String, Option<String>)> = sqlx::query_as(
            "SELECT coupon_id, state, transition_key
             FROM pos_test_coupon_usage WHERE store_id = $1 AND order_id = $2 FOR UPDATE",
        )
        .bind(transition.store as i64)
        .bind(transition.order_id as i64)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| UsageError::Storage(e.to_string()))?;
        let Some((coupon_id, state, tkey)) = row else {
            return Err(UsageError::Missing);
        };
        if coupon_id != transition.coupon_id as i64 {
            return Err(UsageError::Conflict);
        }
        if state == "committed" {
            if tkey.as_deref() != Some(transition.request_key.as_str()) {
                return Err(UsageError::Conflict);
            }
            return Ok(CouponUsageReceipt {
                coupon_id: transition.coupon_id,
                state: UsageState::Committed,
                replayed: true,
            });
        }
        if state != "reserved" {
            return Err(UsageError::Conflict);
        }
        sqlx::query(
            "UPDATE pos_test_coupon_usage SET state = 'committed', transition_key = $3
             WHERE store_id = $1 AND order_id = $2",
        )
        .bind(transition.store as i64)
        .bind(transition.order_id as i64)
        .bind(&transition.request_key)
        .execute(&mut **tx)
        .await
        .map_err(|e| UsageError::Storage(e.to_string()))?;
        Ok(CouponUsageReceipt {
            coupon_id: transition.coupon_id,
            state: UsageState::Committed,
            replayed: false,
        })
    }

    async fn release_usage(
        &self,
        tx: &mut Transaction<'t, Postgres>,
        transition: &CouponUsageTransition,
    ) -> Result<CouponUsageReceipt, UsageError> {
        transition.validate()?;
        self.calls.fetch_add(1, Ordering::SeqCst);
        let row: Option<(i64, String, Option<String>)> = sqlx::query_as(
            "SELECT coupon_id, state, transition_key
             FROM pos_test_coupon_usage WHERE store_id = $1 AND order_id = $2 FOR UPDATE",
        )
        .bind(transition.store as i64)
        .bind(transition.order_id as i64)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| UsageError::Storage(e.to_string()))?;
        let Some((coupon_id, state, tkey)) = row else {
            return Err(UsageError::Missing);
        };
        if coupon_id != transition.coupon_id as i64 {
            return Err(UsageError::Conflict);
        }
        if state == "released" {
            if tkey.as_deref() != Some(transition.request_key.as_str()) {
                return Err(UsageError::Conflict);
            }
            return Ok(CouponUsageReceipt {
                coupon_id: transition.coupon_id,
                state: UsageState::Released,
                replayed: true,
            });
        }
        if state != "reserved" {
            return Err(UsageError::Conflict);
        }
        sqlx::query(
            "UPDATE pos_test_coupon_usage SET state = 'released', transition_key = $3
             WHERE store_id = $1 AND order_id = $2",
        )
        .bind(transition.store as i64)
        .bind(transition.order_id as i64)
        .bind(&transition.request_key)
        .execute(&mut **tx)
        .await
        .map_err(|e| UsageError::Storage(e.to_string()))?;
        Ok(CouponUsageReceipt {
            coupon_id: transition.coupon_id,
            state: UsageState::Released,
            replayed: false,
        })
    }

    async fn load_usage(
        &self,
        tx: &mut Transaction<'t, Postgres>,
        store: u64,
        order_id: u64,
    ) -> Result<Option<CouponUsageReceipt>, UsageError> {
        let row: Option<(i64, String)> = sqlx::query_as(
            "SELECT coupon_id, state FROM pos_test_coupon_usage WHERE store_id = $1 AND order_id = $2",
        )
        .bind(store as i64)
        .bind(order_id as i64)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| UsageError::Storage(e.to_string()))?;
        let Some((coupon_id, state)) = row else {
            return Ok(None);
        };
        let state = match state.as_str() {
            "reserved" => UsageState::Reserved,
            "committed" => UsageState::Committed,
            "released" => UsageState::Released,
            _ => return Err(UsageError::Conflict),
        };
        Ok(Some(CouponUsageReceipt {
            coupon_id: coupon_id as u64,
            state,
            replayed: false,
        }))
    }

    async fn load_rule(
        &self,
        _tx: &mut Transaction<'t, Postgres>,
        store: u64,
        coupon_id: u64,
        currency: [u8; 3],
    ) -> Result<Option<RuleSnapshot<[u8; 3]>>, UsageError> {
        let Some(snap) = self.rules.lock().unwrap().get(&(store, coupon_id)).cloned() else {
            return Ok(None);
        };
        if snap.rule.currency != currency {
            return Err(UsageError::Conflict);
        }
        Ok(Some(snap))
    }

    async fn load_discount_candidates(
        &self,
        tx: &mut Transaction<'t, Postgres>,
        store: u64,
        manual_coupon_id: Option<u64>,
        company_id: Option<u64>,
        currency: [u8; 3],
    ) -> Result<DiscountCandidateSnapshot, UsageError> {
        let manual_rule = match manual_coupon_id {
            None => None,
            Some(id) => self.load_rule(tx, store, id, currency).await?,
        };
        let tier_schedules = match company_id {
            None => Vec::new(),
            Some(cid) => {
                self.load_active_tier_schedules(tx, store, cid, currency)
                    .await?
            }
        };
        Ok(DiscountCandidateSnapshot {
            manual_rule,
            tier_schedules,
        })
    }
}

impl<'t> TierScheduleStore<Transaction<'t, Postgres>> for FakeCouponUsage {
    async fn load_active_tier_schedules(
        &self,
        _tx: &mut Transaction<'t, Postgres>,
        _store: u64,
        _company_id: u64,
        _currency: [u8; 3],
    ) -> Result<Vec<baskrel_coupons::tier::TierDiscountRule<[u8; 3]>>, UsageError> {
        Ok(Vec::new())
    }
}

type ObservedRefunds = Arc<std::sync::Mutex<Vec<([u8; 32], i64)>>>;

#[derive(Clone, Default)]
struct FakeGiftCards {
    observed_orders: Arc<std::sync::Mutex<Vec<Vec<[u8; 32]>>>>,
    observed_refunds: ObservedRefunds,
}

impl FakeGiftCards {
    async fn seed(
        db: &mut PgConnection,
        card_id: u64,
        store: u64,
        card_digest: [u8; 32],
        balance: i64,
    ) {
        sqlx::query(
            "INSERT INTO pos_test_gift_cards (card_id, store_id, digest, currency, balance_minor, held_minor)
             VALUES ($1, $2, $3, 'CAD', $4, 0)
             ON CONFLICT (digest) DO UPDATE SET balance_minor = EXCLUDED.balance_minor, held_minor = 0",
        )
        .bind(card_id as i64)
        .bind(store as i64)
        .bind(card_digest.as_slice())
        .bind(balance)
        .execute(&mut *db)
        .await
        .unwrap();
    }
}

fn parse_card_state(s: &str) -> Result<CardState, AllocationError> {
    match s {
        "held" => Ok(CardState::Held),
        "captured" => Ok(CardState::Captured),
        "released" => Ok(CardState::Released),
        _ => Err(AllocationError::Conflict),
    }
}

impl<'t> GiftCardAllocator<Transaction<'t, Postgres>> for FakeGiftCards {
    async fn reserve_allocations(
        &self,
        tx: &mut Transaction<'t, Postgres>,
        request: &GiftCardAllocationRequest,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        let sorted = request.sorted_items()?;
        self.observed_orders
            .lock()
            .unwrap()
            .push(sorted.iter().map(|i| i.digest).collect());
        let mut receipts = Vec::with_capacity(sorted.len());
        let mut all_replayed = true;
        let mut any_replayed = false;
        let currency =
            std::str::from_utf8(&request.currency).map_err(|_| AllocationError::Invalid)?;
        for item in &sorted {
            let (card_id, row_currency, balance, held): (i64, String, i64, i64) = sqlx::query_as(
                "SELECT card_id, currency, balance_minor, held_minor
                 FROM pos_test_gift_cards WHERE store_id = $1 AND digest = $2 FOR UPDATE",
            )
            .bind(request.store as i64)
            .bind(item.digest.as_slice())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| AllocationError::Storage(e.to_string()))?
            .ok_or(AllocationError::Missing)?;
            if row_currency != currency {
                return Err(AllocationError::CurrencyMismatch);
            }
            let existing: Option<(i64, String, String)> = sqlx::query_as(
                "SELECT amount_minor, state, reserve_key
                 FROM pos_test_gc_allocs WHERE store_id = $1 AND order_id = $2 AND digest = $3",
            )
            .bind(request.store as i64)
            .bind(request.order_id as i64)
            .bind(item.digest.as_slice())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| AllocationError::Storage(e.to_string()))?;
            if let Some((amount, state, rkey)) = existing {
                if amount != item.amount_minor || rkey != request.request_key {
                    return Err(AllocationError::Conflict);
                }
                any_replayed = true;
                receipts.push(GiftCardItemReceipt {
                    card_id: card_id as u64,
                    digest: item.digest,
                    amount_minor: amount,
                    state: parse_card_state(&state)?,
                    balance_minor: balance,
                    available_minor: balance - held,
                    replayed: true,
                });
                continue;
            }
            all_replayed = false;
            if balance - held < item.amount_minor {
                return Err(AllocationError::Insufficient);
            }
            let new_held = held + item.amount_minor;
            sqlx::query(
                "UPDATE pos_test_gift_cards SET held_minor = $3 WHERE store_id = $1 AND digest = $2",
            )
            .bind(request.store as i64)
            .bind(item.digest.as_slice())
            .bind(new_held)
            .execute(&mut **tx)
            .await
            .map_err(|e| AllocationError::Storage(e.to_string()))?;
            sqlx::query(
                "INSERT INTO pos_test_gc_allocs
                 (store_id, order_id, digest, card_id, amount_minor, state, reserve_key)
                 VALUES ($1, $2, $3, $4, $5, 'held', $6)",
            )
            .bind(request.store as i64)
            .bind(request.order_id as i64)
            .bind(item.digest.as_slice())
            .bind(card_id)
            .bind(item.amount_minor)
            .bind(&request.request_key)
            .execute(&mut **tx)
            .await
            .map_err(|e| AllocationError::Storage(e.to_string()))?;
            receipts.push(GiftCardItemReceipt {
                card_id: card_id as u64,
                digest: item.digest,
                amount_minor: item.amount_minor,
                state: CardState::Held,
                balance_minor: balance,
                available_minor: balance - new_held,
                replayed: false,
            });
        }
        if any_replayed && !all_replayed {
            return Err(AllocationError::Conflict);
        }
        Ok(GiftCardAllocationReceipt {
            allocations: receipts,
            replayed: all_replayed,
        })
    }

    async fn capture_allocations(
        &self,
        tx: &mut Transaction<'t, Postgres>,
        transition: &GiftCardAllocationTransition,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        transition.validate()?;
        let mut items = transition.items.clone();
        items.sort_by_key(|i| i.digest);
        let mut receipts = Vec::with_capacity(items.len());
        let mut all_replayed = true;
        let mut any_replayed = false;
        for item in items {
            let (card_id, balance, held): (i64, i64, i64) = sqlx::query_as(
                "SELECT card_id, balance_minor, held_minor
                 FROM pos_test_gift_cards WHERE store_id = $1 AND digest = $2 FOR UPDATE",
            )
            .bind(transition.store as i64)
            .bind(item.digest.as_slice())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| AllocationError::Storage(e.to_string()))?
            .ok_or(AllocationError::Missing)?;
            let (amount, state): (i64, String) = sqlx::query_as(
                "SELECT amount_minor, state FROM pos_test_gc_allocs
                 WHERE store_id = $1 AND order_id = $2 AND digest = $3",
            )
            .bind(transition.store as i64)
            .bind(transition.order_id as i64)
            .bind(item.digest.as_slice())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| AllocationError::Storage(e.to_string()))?
            .ok_or(AllocationError::Missing)?;
            if amount != item.amount_minor {
                return Err(AllocationError::Conflict);
            }
            if state == "captured" {
                any_replayed = true;
                receipts.push(GiftCardItemReceipt {
                    card_id: card_id as u64,
                    digest: item.digest,
                    amount_minor: amount,
                    state: CardState::Captured,
                    balance_minor: balance,
                    available_minor: balance - held,
                    replayed: true,
                });
                continue;
            }
            all_replayed = false;
            if state != "held" {
                return Err(AllocationError::Conflict);
            }
            let new_balance = balance - amount;
            let new_held = held - amount;
            sqlx::query(
                "UPDATE pos_test_gift_cards SET balance_minor = $3, held_minor = $4
                 WHERE store_id = $1 AND digest = $2",
            )
            .bind(transition.store as i64)
            .bind(item.digest.as_slice())
            .bind(new_balance)
            .bind(new_held)
            .execute(&mut **tx)
            .await
            .map_err(|e| AllocationError::Storage(e.to_string()))?;
            sqlx::query(
                "UPDATE pos_test_gc_allocs SET state = 'captured'
                 WHERE store_id = $1 AND order_id = $2 AND digest = $3",
            )
            .bind(transition.store as i64)
            .bind(transition.order_id as i64)
            .bind(item.digest.as_slice())
            .execute(&mut **tx)
            .await
            .map_err(|e| AllocationError::Storage(e.to_string()))?;
            receipts.push(GiftCardItemReceipt {
                card_id: card_id as u64,
                digest: item.digest,
                amount_minor: amount,
                state: CardState::Captured,
                balance_minor: new_balance,
                available_minor: new_balance - new_held,
                replayed: false,
            });
        }
        if any_replayed && !all_replayed {
            return Err(AllocationError::Conflict);
        }
        Ok(GiftCardAllocationReceipt {
            allocations: receipts,
            replayed: all_replayed,
        })
    }

    async fn release_allocations(
        &self,
        tx: &mut Transaction<'t, Postgres>,
        transition: &GiftCardAllocationTransition,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        transition.validate()?;
        let mut items = transition.items.clone();
        items.sort_by_key(|i| i.digest);
        let mut receipts = Vec::with_capacity(items.len());
        let mut all_replayed = true;
        let mut any_replayed = false;
        for item in items {
            let (card_id, balance, held): (i64, i64, i64) = sqlx::query_as(
                "SELECT card_id, balance_minor, held_minor
                 FROM pos_test_gift_cards WHERE store_id = $1 AND digest = $2 FOR UPDATE",
            )
            .bind(transition.store as i64)
            .bind(item.digest.as_slice())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| AllocationError::Storage(e.to_string()))?
            .ok_or(AllocationError::Missing)?;
            let (amount, state): (i64, String) = sqlx::query_as(
                "SELECT amount_minor, state FROM pos_test_gc_allocs
                 WHERE store_id = $1 AND order_id = $2 AND digest = $3",
            )
            .bind(transition.store as i64)
            .bind(transition.order_id as i64)
            .bind(item.digest.as_slice())
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| AllocationError::Storage(e.to_string()))?
            .ok_or(AllocationError::Missing)?;
            if amount != item.amount_minor {
                return Err(AllocationError::Conflict);
            }
            if state == "released" {
                any_replayed = true;
                receipts.push(GiftCardItemReceipt {
                    card_id: card_id as u64,
                    digest: item.digest,
                    amount_minor: amount,
                    state: CardState::Released,
                    balance_minor: balance,
                    available_minor: balance - held,
                    replayed: true,
                });
                continue;
            }
            all_replayed = false;
            if state != "held" {
                return Err(AllocationError::Conflict);
            }
            let new_held = held - amount;
            sqlx::query(
                "UPDATE pos_test_gift_cards SET held_minor = $3 WHERE store_id = $1 AND digest = $2",
            )
            .bind(transition.store as i64)
            .bind(item.digest.as_slice())
            .bind(new_held)
            .execute(&mut **tx)
            .await
            .map_err(|e| AllocationError::Storage(e.to_string()))?;
            sqlx::query(
                "UPDATE pos_test_gc_allocs SET state = 'released'
                 WHERE store_id = $1 AND order_id = $2 AND digest = $3",
            )
            .bind(transition.store as i64)
            .bind(transition.order_id as i64)
            .bind(item.digest.as_slice())
            .execute(&mut **tx)
            .await
            .map_err(|e| AllocationError::Storage(e.to_string()))?;
            receipts.push(GiftCardItemReceipt {
                card_id: card_id as u64,
                digest: item.digest,
                amount_minor: amount,
                state: CardState::Released,
                balance_minor: balance,
                available_minor: balance - new_held,
                replayed: false,
            });
        }
        if any_replayed && !all_replayed {
            return Err(AllocationError::Conflict);
        }
        Ok(GiftCardAllocationReceipt {
            allocations: receipts,
            replayed: all_replayed,
        })
    }

    async fn refund_allocation(
        &self,
        tx: &mut Transaction<'t, Postgres>,
        request: &GiftCardRefundRequest,
    ) -> Result<GiftCardRefundReceipt, AllocationError> {
        request.validate()?;
        let prior_payment_refunds: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_payments.events
             WHERE order_id = $1 AND capture_id IS NOT NULL",
        )
        .bind(request.order_id as i64)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| AllocationError::Storage(e.to_string()))?;
        self.observed_refunds
            .lock()
            .unwrap()
            .push((request.item.digest, prior_payment_refunds));
        let (card_id, balance, held): (i64, i64, i64) = sqlx::query_as(
            "SELECT card_id, balance_minor, held_minor
             FROM pos_test_gift_cards WHERE store_id = $1 AND digest = $2 FOR UPDATE",
        )
        .bind(request.store as i64)
        .bind(request.item.digest.as_slice())
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| AllocationError::Storage(e.to_string()))?
        .ok_or(AllocationError::Missing)?;
        let (amount, state, refunded): (i64, String, i64) = sqlx::query_as(
            "SELECT amount_minor, state, refunded_minor FROM pos_test_gc_allocs
             WHERE store_id = $1 AND order_id = $2 AND digest = $3",
        )
        .bind(request.store as i64)
        .bind(request.order_id as i64)
        .bind(request.item.digest.as_slice())
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| AllocationError::Storage(e.to_string()))?
        .ok_or(AllocationError::Missing)?;
        if state != "captured" {
            return Err(AllocationError::Conflict);
        }
        let prior: Option<(i64, Vec<u8>, i64)> = sqlx::query_as(
            "SELECT order_id, digest, amount_minor FROM pos_test_gc_refunds
             WHERE store_id = $1 AND refund_id = $2::text::numeric",
        )
        .bind(request.store as i64)
        .bind(request.item.refund_id.to_string())
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| AllocationError::Storage(e.to_string()))?;
        if let Some((oid, dig, amt)) = prior {
            if oid != request.order_id as i64
                || dig != request.item.digest.as_slice()
                || amt != request.item.amount_minor
            {
                return Err(AllocationError::Conflict);
            }
            return Ok(GiftCardRefundReceipt {
                card_id: card_id as u64,
                digest: request.item.digest,
                refund_id: request.item.refund_id,
                refunded_minor: refunded,
                balance_minor: balance,
                available_minor: balance - held,
                replayed: true,
            });
        }
        if refunded + request.item.amount_minor > amount {
            return Err(AllocationError::Insufficient);
        }
        let new_refunded = refunded + request.item.amount_minor;
        let new_balance = balance + request.item.amount_minor;
        sqlx::query(
            "UPDATE pos_test_gift_cards SET balance_minor = $3 WHERE store_id = $1 AND digest = $2",
        )
        .bind(request.store as i64)
        .bind(request.item.digest.as_slice())
        .bind(new_balance)
        .execute(&mut **tx)
        .await
        .map_err(|e| AllocationError::Storage(e.to_string()))?;
        sqlx::query(
            "UPDATE pos_test_gc_allocs SET refunded_minor = $4
             WHERE store_id = $1 AND order_id = $2 AND digest = $3",
        )
        .bind(request.store as i64)
        .bind(request.order_id as i64)
        .bind(request.item.digest.as_slice())
        .bind(new_refunded)
        .execute(&mut **tx)
        .await
        .map_err(|e| AllocationError::Storage(e.to_string()))?;
        sqlx::query(
            "INSERT INTO pos_test_gc_refunds (store_id, order_id, digest, refund_id, amount_minor)
             VALUES ($1, $2, $3, $4::text::numeric, $5)",
        )
        .bind(request.store as i64)
        .bind(request.order_id as i64)
        .bind(request.item.digest.as_slice())
        .bind(request.item.refund_id.to_string())
        .bind(request.item.amount_minor)
        .execute(&mut **tx)
        .await
        .map_err(|e| AllocationError::Storage(e.to_string()))?;
        Ok(GiftCardRefundReceipt {
            card_id: card_id as u64,
            digest: request.item.digest,
            refund_id: request.item.refund_id,
            refunded_minor: new_refunded,
            balance_minor: new_balance,
            available_minor: new_balance - held,
            replayed: false,
        })
    }

    async fn load_allocations(
        &self,
        tx: &mut Transaction<'t, Postgres>,
        store: u64,
        order_id: u64,
    ) -> Result<Option<GiftCardAllocationReceipt>, AllocationError> {
        let rows: Vec<(i64, Vec<u8>, i64, String)> = sqlx::query_as(
            "SELECT card_id, digest, amount_minor, state
             FROM pos_test_gc_allocs WHERE store_id = $1 AND order_id = $2 ORDER BY digest",
        )
        .bind(store as i64)
        .bind(order_id as i64)
        .fetch_all(&mut **tx)
        .await
        .map_err(|e| AllocationError::Storage(e.to_string()))?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut allocations = Vec::with_capacity(rows.len());
        for (card_id, dig, amount_minor, state) in rows {
            let dig_arr: [u8; 32] = dig.try_into().map_err(|_| AllocationError::Conflict)?;
            allocations.push(GiftCardItemReceipt {
                card_id: card_id as u64,
                digest: dig_arr,
                amount_minor,
                state: parse_card_state(&state)?,
                balance_minor: 0,
                available_minor: 0,
                replayed: false,
            });
        }
        Ok(Some(GiftCardAllocationReceipt {
            allocations,
            replayed: false,
        }))
    }
}

fn catalog_line(line_id: u64, variant_id: u64, unit_price_minor: i64, qty: u32) -> BasketLine {
    BasketLine {
        line_id,
        description: format!("Item {variant_id}"),
        quantity_units: qty,
        kind: BasketLineKind::Catalog {
            product_id: variant_id,
            variant_id,
            sku: format!("SKU-{variant_id}"),
            label: format!("Product {variant_id}"),
            unit_price_minor,
            tax_class: "std".into(),
            categories: vec![1],
            on_sale: false,
            eligible: true,
            unit_id: 1,
        },
    }
}

fn custom_line(line_id: u64, unit_price_minor: i64, qty: u32) -> BasketLine {
    BasketLine {
        line_id,
        description: "Gift wrap".into(),
        quantity_units: qty,
        kind: BasketLineKind::Custom {
            sku: "WRAP".into(),
            label: "Gift Wrap".into(),
            unit_price_minor,
            tax_class: "exempt".into(),
            discountable: false,
            returnable: true,
            unit_id: 1,
        },
    }
}

fn cashier(store: u64, order: u64, permission: PosPermission) -> Authorized<PosCommand> {
    mint_permit(
        store,
        7,
        PosCommand {
            permission,
            store,
            register_id: store,
            session_id: store,
            expected_revision: 0,
            order_id: Some(order),
            amount_minor: None,
            effect: None,
        },
    )
}

async fn counter_buyers(
    db: &mut PgConnection,
    store: u64,
) -> Vec<baskrel_pos_postgres::customers::CustomerMatch> {
    accounts::migrate(db).await.unwrap();
    let contact = Contact::Email("Family@example.test");
    let permit = || cashier(store, 1, PosPermission::Checkout);
    transaction(db, async |tx| {
        create_customer(tx, permit(), 777, "Alex", contact).await?;
        create_customer(tx, permit(), 778, "Robin", contact).await?;
        lookup_customers(tx, permit(), Contact::Email("family@example.test")).await
    })
    .await
    .unwrap()
}

async fn enroll_counter_buyers(db: &mut PgConnection, store: u64, customers: &[u64]) {
    transaction(db, async |tx| {
        accounts::upsert_tier_def(
            tx,
            store,
            accounts::TierDefInput {
                tier_key: "basic".into(),
                active: true,
                approval_required: false,
            },
            None,
            1,
            1,
        )
        .await?;
        for &id in customers {
            accounts::register_verified_account(
                tx,
                store,
                &accounts::RegistrationInput {
                    account_id: id,
                    customer_id: id,
                    request_key: format!("verified-{id}"),
                    tier_key: "basic".into(),
                    profile: Default::default(),
                },
                1,
                1,
            )
            .await?;
        }
        Ok::<_, accounts::Error>(())
    })
    .await
    .unwrap();
}

async fn assert_counter_history(
    db: &mut PgConnection,
    store: u64,
    account: u64,
    id: i64,
    variant: i64,
) {
    let session = orders::BuyerSession {
        store,
        account,
        revision: 1,
    };
    transaction(db, async |tx| {
        let detail = orders::buyer_detail(tx, session, orders::PurchaseRef::Id(id), Cad)
            .await?
            .unwrap();
        assert_eq!(
            detail.original.lines[0].label,
            Some(orders::PurchaseLabel {
                line_id: 1,
                name: format!("Item {variant}"),
                variant: Some(format!("Product {variant}")),
            })
        );
        let page = orders::list_buyer_orders(
            tx,
            session,
            &orders::BuyerQuery {
                search: Some(format!("item {variant}")),
                ..Default::default()
            },
            None,
        )
        .await?;
        assert!(page.items.iter().any(|item| item.order_id == id));
        Ok::<_, orders::Error>(())
    })
    .await
    .unwrap();
}

async fn personal_sale(
    db: &mut PgConnection,
    store: u64,
    account: u64,
    id: i64,
) -> Option<orders::BuyerOrder> {
    transaction(db, async |tx| {
        orders::buyer_order(
            tx,
            orders::BuyerSession {
                store,
                account,
                revision: 1,
            },
            orders::PurchaseRef::Id(id),
        )
        .await
    })
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn counter_customer_directory_requires_checkout_and_returns_names() {
    let mut db = connect_all().await;
    accounts::migrate(&mut db).await.unwrap();
    let checkout = || cashier(14201, 1, PosPermission::Checkout);
    transaction(&mut db, async |tx| {
        let phone = Contact::Phone("+15145550123");
        for (id, name) in [(2, "Robin"), (1, "Alex")] {
            create_customer(tx, checkout(), id, name, phone).await?;
        }
        create_customer(tx, checkout(), 1, "Alex", phone).await?;
        assert!(matches!(
            create_customer(tx, checkout(), 1, "Robin", phone).await,
            Err(Error::Conflict)
        ));
        assert!(
            create_customer(
                tx,
                cashier(14201, 1, PosPermission::LookupItem),
                3,
                "Lee",
                phone
            )
            .await
            .is_err()
        );
        for contact in [Contact::Email("not-an-address"), Contact::Phone("+00")] {
            assert!(matches!(
                create_customer(tx, checkout(), 3, "Lee", contact).await,
                Err(Error::Invalid)
            ));
        }
        let names = lookup_customers(tx, checkout(), phone).await?;
        assert_eq!(
            baskrel_pos_postgres::receipts::preference(tx, checkout(), &names[0]).await?,
            None
        );
        assert_eq!(
            names.iter().map(|m| m.name()).collect::<Vec<_>>(),
            ["Alex", "Robin"]
        );
        assert!(
            lookup_customers(tx, cashier(14202, 1, PosPermission::Checkout), phone)
                .await?
                .is_empty()
        );
        assert!(
            lookup_customers(tx, cashier(14201, 1, PosPermission::LookupItem), phone)
                .await
                .is_err()
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

fn mint_permit<C: Operation<Permission = PosPermission> + Clone>(
    store: u64,
    person: u64,
    command: C,
) -> Authorized<C> {
    let mut access = Access::bootstrap(
        store,
        person,
        [command.permission()],
        u128::from(store) + 999,
        TestVerifier,
    );
    let actor = Actor {
        store,
        person,
        profile: Profile::Admin,
        client: 1,
    };
    let session = access.sign_in(actor, 100, 1_000_000).unwrap();
    if command.permission().protection() == Protection::Routine {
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
fn return_permit_with_cutoff(
    store: u64,
    register_id: u64,
    session_id: u64,
    expected_revision: u64,
    order_id: u64,
    line_id: u64,
    quantity_thousandths: i64,
    disposition: ReturnDisposition,
    amount_minor: i64,
    post_close: bool,
    variance_reason: Option<&str>,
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
                post_close,
                variance_reason: variance_reason.map(ToOwned::to_owned),
                refunds,
            }),
        },
    )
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
    return_permit_with_cutoff(
        store,
        register_id,
        session_id,
        expected_revision,
        order_id,
        line_id,
        quantity_thousandths,
        disposition,
        amount_minor,
        false,
        None,
        refunds,
        actor,
    )
}

#[allow(clippy::too_many_arguments)]
fn abort_paid_permit_with_cutoff(
    store: u64,
    register_id: u64,
    session_id: u64,
    expected_revision: u64,
    order_id: u64,
    amount_minor: i64,
    post_close: bool,
    variance_reason: Option<&str>,
    refunds: Vec<(u64, String, i64, i64)>,
    actor: u64,
) -> Authorized<PosCommand> {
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
            effect: Some(PosCommandEffect::AbortPaid {
                order_id,
                session_id,
                currency: *b"CAD",
                post_close,
                variance_reason: variance_reason.map(ToOwned::to_owned),
                refunds,
            }),
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn abort_paid_permit(
    store: u64,
    register_id: u64,
    session_id: u64,
    expected_revision: u64,
    order_id: u64,
    amount_minor: i64,
    refunds: Vec<(u64, String, i64, i64)>,
    actor: u64,
) -> Authorized<PosCommand> {
    abort_paid_permit_with_cutoff(
        store,
        register_id,
        session_id,
        expected_revision,
        order_id,
        amount_minor,
        false,
        None,
        refunds,
        actor,
    )
}

const NO_PERMIT: Option<Authorized<PosCommand>> = None;

#[allow(clippy::too_many_arguments)]
fn reclassify_permit_with_cutoff(
    store: u64,
    register_id: u64,
    session_id: u64,
    expected_revision: u64,
    order_id: u64,
    original_payment_id: u64,
    from_tender_code: &str,
    to_tender_code: &str,
    amount_minor: i64,
    post_close: bool,
    actor: u64,
) -> Authorized<PosCommand> {
    mint_permit(
        store,
        actor,
        PosCommand {
            permission: PosPermission::TenderReclassify,
            store,
            register_id,
            session_id,
            expected_revision,
            order_id: Some(order_id),
            amount_minor: Some(amount_minor),
            effect: Some(PosCommandEffect::Reclassify {
                original_payment_id,
                from_tender_code: from_tender_code.into(),
                to_tender_code: to_tender_code.into(),
                amount_minor,
                currency: *b"CAD",
                post_close,
            }),
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn reclassify_permit(
    store: u64,
    register_id: u64,
    session_id: u64,
    expected_revision: u64,
    order_id: u64,
    original_payment_id: u64,
    from_tender_code: &str,
    to_tender_code: &str,
    amount_minor: i64,
    actor: u64,
) -> Authorized<PosCommand> {
    reclassify_permit_with_cutoff(
        store,
        register_id,
        session_id,
        expected_revision,
        order_id,
        original_payment_id,
        from_tender_code,
        to_tender_code,
        amount_minor,
        false,
        actor,
    )
}

#[allow(clippy::too_many_arguments)]
fn variance_permit(
    store: u64,
    register_id: u64,
    session_id: u64,
    expected_revision: u64,
    order_id: Option<u64>,
    tender_code: Option<&str>,
    delta_minor: i64,
    actor: u64,
) -> Authorized<PosCommand> {
    mint_permit(
        store,
        actor,
        PosCommand {
            permission: PosPermission::RecordPostCloseVariance,
            store,
            register_id,
            session_id,
            expected_revision,
            order_id,
            amount_minor: Some(delta_minor),
            effect: Some(PosCommandEffect::PostCloseVariance {
                order_id,
                tender_code: tender_code.map(ToOwned::to_owned),
                delta_minor,
                currency: *b"CAD",
            }),
        },
    )
}

#[allow(clippy::too_many_arguments)]
async fn prepare_and_archive<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store: u64,
    register_id: u64,
    session_id: u64,
    report: &str,
    actor: u64,
    now_ms: i64,
    document: Vec<u8>,
) -> Result<baskrel_pos_postgres::reconcile::ArchivedZClose, Error> {
    let prepared = prepare_z_close(
        tx,
        &PrepareZCloseRequest {
            store,
            register_id,
            session_id,
            report,
            zone: "America/Toronto",
            period_start_ms: None,
            period_end_ms: None,
            document: document.clone(),
        },
    )
    .await?;
    archive_z_close(
        tx,
        &ArchiveZCloseRequest {
            store,
            register_id,
            session_id,
            report,
            zone: "America/Toronto",
            period_start_ms: None,
            period_end_ms: None,
            actor,
            now_ms,
            document,
            expected_fingerprint: prepared.fingerprint,
        },
    )
    .await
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

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn full_shift_lifecycle_barcode_custom_coupon_split_rounding_park_dst_and_z_close() {
    let mut db = connect_all().await;
    let store = 1001;
    let register_id = 1;
    let session_id = 10;
    let location = 1;
    let variant = 5001;
    let cfg = register_cfg(store, register_id);
    let catalog = tender_catalog();
    let rates = rate_hst();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();

    // Opening stock: 5 units.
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

    // Register device, open session on 2026-03-07 before DST spring-forward, record shift and float movement.
    let opened_at_ms = 1_772_913_600_000_i64; // 2026-03-07T20:00:00Z
    let session = transaction(&mut db, async |tx| {
        register_device(tx, &cfg).await?;
        let s = open_session(
            tx,
            &OpenSessionRequest {
                session_id,
                config: &cfg,
                actor: 7,
                at_ms: opened_at_ms,
                local_day: "2026-03-07",
                opening_float_minor: None,
                request_key: "sess-10-open",
            },
        )
        .await?;
        let shift = OperatorShift {
            store,
            register_id,
            session_id,
            operator_person: 7,
            started_at_ms: opened_at_ms,
            ended_at_ms: None,
        };
        record_shift_start(tx, 1, &shift, "shift-1").await?;
        let s = record_cash_movement(
            tx,
            &CashMovementRequest {
                store,
                session_id,
                expected_revision: s.revision(),
                movement: CashMovement {
                    id: 1,
                    kind: CashMovementKind::FloatOpen,
                    amount_minor: 10_000,
                    reason: "Opening float".into(),
                    actor: 7,
                    at_ms: opened_at_ms + 1_000,
                },
                request_key: "mov-1",
            },
        )
        .await?;
        Ok::<_, Error>(s)
    })
    .await
    .unwrap();
    assert_eq!(session.expected_cash_minor(), Some(10_000));

    // Park and resume a basket — zero inventory reservations and zero coupon calls.
    let mut basket = CounterBasket::new(1, store, register_id).unwrap();
    basket
        .add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    basket.add_line(custom_line(2, 203, 1)).unwrap();
    basket.set_coupon(42).unwrap();

    let resumed = transaction(&mut db, async |tx| {
        let rev = save_basket(tx, &basket, None).await?;
        assert_eq!(rev, basket.revision());
        let parked = park_basket(tx, store, 1).await?;
        assert_eq!(parked.status(), baskrel_pos::basket::BasketStatus::Parked);
        let list = list_parked_baskets(tx, store, register_id).await?;
        assert_eq!(list.len(), 1);
        let res = resume_basket(tx, store, 1).await?;
        assert_eq!(res.status(), baskrel_pos::basket::BasketStatus::Active);
        let mut scratch = CounterBasket::new(2, store, register_id).unwrap();
        scratch.add_line(custom_line(1, 100, 1)).unwrap();
        let srev = save_basket(tx, &scratch, None).await?;
        assert_eq!(srev, scratch.revision());
        let disc = discard_basket(tx, store, 2).await?;
        assert_eq!(disc.status(), baskrel_pos::basket::BasketStatus::Discarded);
        let loaded = load_basket(tx, store, 1).await?;
        Ok::<_, Error>(loaded)
    })
    .await
    .unwrap();

    let res_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_inventory.lines WHERE location_id = $1 AND variant_id = $2",
    )
    .bind(location)
    .bind(variant)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(res_count, 0);
    assert_eq!(coupons.call_count(), 0);

    // Quote with 10% coupon on catalog item (1000 - 100 = 900 net, +135 tax = 1035 gross)
    // + exempt custom item (203) => 1238 exact pennies!
    let rule = Rule::new(42, Cad, Benefit::Percent(1_000));
    coupons.register_rule(store, &rule, 1, true);
    let ctx = Context {
        now: (opened_at_ms + 5_000).div_euclid(1_000),
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(1_000, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let cq_42 = (&rule, &ctx);
    let quoted = quote_basket::<Cad, i64>(
        &resumed,
        Cad,
        RoundAt::Line,
        |tax_class| match tax_class {
            "std" => Ok(Treatment::Taxable(&rates)),
            _ => Ok(Treatment::Exempt),
        },
        Some((&rule, &ctx)),
    )
    .unwrap();
    let order_gross = quoted.cart_quote.totals.gross.minor;
    assert_eq!(order_gross, 1_238);
    let sale_stamp = Stamp {
        actor: 7,
        at_ms: opened_at_ms + 5_000,
    };
    let order = Order::new(quoted.cart_quote, sale_stamp).unwrap();
    let line_meta = metadata_from_quote(&quoted.line_metadata);
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, StockKey { location, variant }),
    }];
    // Split tender: 600 card + cash for exact 638 rounded to nearest 5¢ => 640 (+2 rounding delta).
    let entries = [
        TenderSplitEntry {
            tender_code: "card".into(),
            amount_minor: 600,
            external_ref: Some("TERM-001".into()),
            gift_card_digest: None,
            payment_id: 900_001,
        },
        TenderSplitEntry {
            tender_code: "cash".into(),
            amount_minor: 1_000,
            external_ref: None,
            gift_card_digest: None,
            payment_id: 900_002,
        },
    ];

    let stock_expires_ms = db_now_ms(&mut db).await + 600_000;
    let receipt = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id,
                basket_id: Some(1),
                expected_basket_revision: Some(resumed.revision()),
                order_id: 50_001,
                order_number: None,
                order: &order,
                line_metadata: &line_meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 42,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some(cq_42),
                tier_purchase: None,
                entries: &entries,
                catalog: &catalog,
                rounding: CashRoundingPolicy::NearestIncrement { increment_minor: 5 },
                base_command_id: 1,
                stamp: sale_stamp,
                request_key: "sale-50001",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(receipt.state, SaleState::Completed);
    assert!(!receipt.replayed);
    use baskrel_pos_postgres::receipts::{Choice, Request, prepare};
    let anonymous = transaction(&mut db, async |tx| {
        let permit = mint_permit(
            store,
            7,
            PosCommand {
                permission: PosPermission::Checkout,
                store,
                register_id,
                session_id,
                expected_revision: 0,
                order_id: Some(50_001),
                amount_minor: None,
                effect: None,
            },
        );
        prepare(
            tx,
            permit,
            Request::Once(
                Choice {
                    print: false,
                    email: true,
                },
                Some("guest@example.test".into()),
            ),
        )
        .await
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!anonymous.print);
    assert_eq!(anonymous.email.as_deref(), Some("guest@example.test"));
    assert_eq!(
        receipt.stock_state,
        Some(baskrel_inventory::State::Captured)
    );

    // Order totals stay exact pennies (1238), not rounded (1240).
    let persisted_order = transaction(&mut db, async |tx| {
        orders::load::<Cad, i64>(tx, 50_001, Cad).await
    })
    .await
    .unwrap();
    assert_eq!(persisted_order.totals().gross.minor, 1_238);
    assert_eq!(persisted_order.balance(), OrderBalance::Settled);
    assert!(matches!(
        persisted_order.status(),
        OrderStatus::Completed(_)
    ));

    // Drawer reflects rounded cash collected (10000 + 640 = 10640).
    let reloaded_session = transaction(&mut db, async |tx| {
        load_session(tx, store, session_id).await
    })
    .await
    .unwrap();
    assert_eq!(reloaded_session.cash_sales_minor(), 640);
    assert_eq!(reloaded_session.expected_cash_minor(), Some(10_640));

    // Coupon usage transitioned to Committed.
    let coupon_state: String = sqlx::query_scalar(
        "SELECT state FROM pos_test_coupon_usage WHERE store_id = $1 AND order_id = $2",
    )
    .bind(store as i64)
    .bind(50_001_i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(coupon_state, "committed");

    // sale_tenders stores zero raw bearer secrets (gift_card_digest IS NULL for cash/card).
    let non_null_digests: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_pos.sale_tenders
         WHERE store_id = $1 AND order_id = $2 AND gift_card_digest IS NOT NULL",
    )
    .bind(store as i64)
    .bind(50_001_i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(non_null_digests, 0);

    // Exact retry returns replayed: true across all participating adapters without double-counting.
    let retry = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id,
                basket_id: Some(1),
                expected_basket_revision: Some(resumed.revision()),
                order_id: 50_001,
                order_number: None,
                order: &order,
                line_metadata: &line_meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 42,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some(cq_42),
                tier_purchase: None,
                entries: &entries,
                catalog: &catalog,
                rounding: CashRoundingPolicy::NearestIncrement { increment_minor: 5 },
                base_command_id: 1,
                stamp: sale_stamp,
                request_key: "sale-50001",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(retry.replayed);
    assert!(retry.order_replayed);
    assert_eq!(retry.stock_replayed, Some(true));
    assert_eq!(retry.coupon_replayed, Some(true));

    let after_retry = transaction(&mut db, async |tx| {
        load_session(tx, store, session_id).await
    })
    .await
    .unwrap();
    assert_eq!(after_retry.cash_sales_minor(), 640);

    // DST rollover check (2026-03-07 -> 2026-03-08) and Z-close archival + reconciliation.
    let closed_at_ms = 1_772_964_000_000_i64; // 2026-03-08T10:00:00Z
    assert!(after_retry.is_overdue("2026-03-08", closed_at_ms, 86_400_000));

    let closed = transaction(&mut db, async |tx| {
        record_shift_end(tx, store, 1, closed_at_ms).await?;
        close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id,
                expected_revision: after_retry.revision(),
                actor: 7,
                at_ms: closed_at_ms,
                closed_local_day: "2026-03-08",
                counted_cash_minor: Some(10_640),
                closing_note: Some("Balanced across DST"),
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(closed.open_partial_count, 0);
    assert_eq!(closed.summary.variance_minor, Some(0));

    let archived = transaction(&mut db, async |tx| {
        prepare_and_archive(
            tx,
            store,
            register_id,
            session_id,
            "z-close",
            7,
            closed_at_ms + 1_000,
            b"Z-CLOSE DOC".to_vec(),
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(archived.summary.local_day, "2026-03-08");
    assert_eq!(archived.summary.gross_sales_minor, 1_238);
    assert_eq!(archived.summary.cash_rounding_delta_minor, 2);
    assert_eq!(archived.summary.z_close_fingerprint, archived.fingerprint);

    let daily = DailyCompletionSummary {
        store,
        currency: "CAD".into(),
        day: "2026-03-08".into(),
        start_ms: opened_at_ms,
        end_ms: closed_at_ms,
        gross_completed_minor: 1_238,
        refunds_minor: 0,
        tenders: vec![
            TenderBucketTotal {
                tender_code: "card".into(),
                captures_minor: 600,
                refunds_minor: 0,
                net_minor: 600,
            },
            TenderBucketTotal {
                tender_code: "cash".into(),
                captures_minor: 638,
                refunds_minor: 0,
                net_minor: 638,
            },
        ],
    };
    let recon = transaction(&mut db, async |tx| {
        build_reconciliation(tx, store, "z-close", "2026-03-08", &daily).await
    })
    .await
    .unwrap();
    assert_eq!(recon.status, ReconciliationStatus::Balanced);
    assert_eq!(recon.cash_rounding_delta_minor, 2);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn partial_split_tender_recovers_in_later_session_and_aborts_cleanly() {
    partial_split(false).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn erased_partial_split_cannot_republish_a_buyer() {
    partial_split(true).await;
}

async fn partial_split(erase: bool) {
    let mut db = connect_all().await;
    let store = if erase { 901002 } else { 1002 };
    let buyers = counter_buyers(&mut db, store).await;
    let permit = |order, session| {
        mint_permit(
            store,
            7,
            PosCommand {
                permission: PosPermission::Checkout,
                store,
                register_id: 1,
                session_id: session,
                expected_revision: 0,
                order_id: Some(order),
                amount_minor: None,
                effect: None,
            },
        )
    };
    let register_id = 1;
    let location = 1;
    let variant = if erase { 905002 } else { 5002 };
    let order_id = if erase { 9060001 } else { 60_001 };
    let payment = if erase { 9060000 } else { 600_000 };
    let cfg = register_cfg(store, register_id);
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let gc_a = digest(if erase { 0xab } else { 0x11 });
    let gc_b = digest(if erase { 0xac } else { 0x22 });

    FakeGiftCards::seed(&mut db, 1, store, gc_a, 500).await;
    FakeGiftCards::seed(&mut db, 2, store, gc_b, 500).await;

    let t0 = 1_773_000_000_000_i64;
    let s1 = transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[Quantity::from_thousandths(
                10_000,
                StockKey { location, variant },
            )],
        )
        .await
        .unwrap();
        register_device(tx, &cfg).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 101,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-03-09",
                opening_float_minor: Some(5_000),
                request_key: "s101-open",
            },
        )
        .await
    })
    .await
    .unwrap();

    // Build two exempt 1000-minor orders (clean round numbers).
    let _make_order = |at_ms: i64| {
        let mut b = CounterBasket::new(1, store, register_id).unwrap();
        b.add_line(BasketLine {
            line_id: 1,
            description: "Box".into(),
            quantity_units: 1,
            kind: BasketLineKind::Catalog {
                product_id: variant as u64,
                variant_id: variant as u64,
                sku: "BOX".into(),
                label: "Box".into(),
                unit_price_minor: 1_000,
                tax_class: "exempt".into(),
                categories: vec![],
                on_sale: false,
                eligible: true,
                unit_id: 1,
            },
        })
        .unwrap();
        let q = quote_basket::<Cad, i64>(&b, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
        let meta = metadata_from_quote(&q.line_metadata);
        (
            Order::new(q.cart_quote, Stamp { actor: 7, at_ms }).unwrap(),
            meta,
        )
    };

    let rule_71 = Rule::new(71, Cad, Benefit::Percent(1_000));
    coupons.register_rule(store, &rule_71, 1, true);
    let ctx_71 = Context {
        now: (t0 + 1_000).div_euclid(1_000),
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(1_000, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let make_coupon_order = |basket_id: u64, at_ms: i64, coupon_id: u64| {
        let mut b = CounterBasket::new(basket_id, store, register_id).unwrap();
        b.add_line(catalog_line(1, variant as u64, 1_000, 1))
            .unwrap();
        b.set_coupon(coupon_id).unwrap();
        let r = Rule::new(coupon_id, Cad, Benefit::Percent(1_000));
        let q = quote_basket::<Cad, i64>(
            &b,
            Cad,
            RoundAt::Line,
            |_| Ok(Treatment::Exempt),
            Some((&r, &ctx_71)),
        )
        .unwrap();
        let meta = metadata_from_quote(&q.line_metadata);
        (
            b,
            Order::new(q.cart_quote, Stamp { actor: 7, at_ms }).unwrap(),
            meta,
        )
    };
    // Sale A (order 60001): cash 200 captured + gc_a 200 held + coupon 71 reserved (card 500 declined).
    let (basket_a, order_a, meta_a) = make_coupon_order(101, t0 + 1_000, 71);
    transaction(&mut db, async |tx| save_basket(tx, &basket_a, None).await)
        .await
        .unwrap();
    let stock_a = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, StockKey { location, variant }),
    }];
    let stock_expires_ms = db_now_ms(&mut db).await + 900_000;
    let sale_a = async |db: &mut PgConnection, index: usize| {
        transaction(db, async |tx| {
            commit_customer_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id: s1.id(),
                    basket_id: Some(101),
                    expected_basket_revision: Some(basket_a.revision()),
                    order_id,
                    order_number: None,
                    order: &order_a,
                    line_metadata: &meta_a,
                    channel: "pos",
                    stock_lines: &stock_a,
                    bundle_lines: &[],
                    stock_expires_ms,
                    shortfall_overrides: &[],
                    coupon: Some(CouponCommitSpec {
                        coupon_id: 71,
                        customer_id: None,
                        expected_rule_revision: Some(1),
                    }),
                    coupon_rule: Some((&rule_71, &ctx_71)),
                    tier_purchase: None,
                    entries: &[
                        TenderSplitEntry {
                            tender_code: "cash".into(),
                            amount_minor: 200,
                            external_ref: None,
                            gift_card_digest: None,
                            payment_id: payment + 1,
                        },
                        TenderSplitEntry {
                            tender_code: "gift_card".into(),
                            amount_minor: 200,
                            external_ref: None,
                            gift_card_digest: Some(gc_a),
                            payment_id: payment + 2,
                        },
                    ],
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: t0 + 1_000,
                    },
                    request_key: if erase { "sale-erased" } else { "sale-60001" },
                },
                &orders::LineChoices::from([(1, None)]),
                &buyers[index],
                permit(order_id as u64, 101),
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await
        })
        .await
    };
    let res_a = sale_a(&mut db, 1).await.unwrap();
    enroll_counter_buyers(&mut db, store, &[777, 778]).await;
    assert!(personal_sale(&mut db, store, 778, order_id).await.is_none());
    assert!(sale_a(&mut db, 0).await.is_err());
    assert_eq!(res_a.state, SaleState::OpenPartial);
    assert_eq!(res_a.stock_state, Some(baskrel_inventory::State::Held));

    // Decision 006: returning against an open order fails closed.
    let open_ret = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 1,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 90,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_000,
                },
                request_key: "sale-60001-open-ret",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                1,
                order_id as u64,
                1,
                1_000,
                ReturnDisposition::Restock,
                900,
                vec![],
                7,
            ),
            |_line_id, _unit| StockKey { location, variant },
        )
        .await
    })
    .await;
    assert!(matches!(open_ret, Err(Error::Invalid)));

    // Close session #1 with open_partial_count == 1 and archive its Z-close.
    let s1_after = transaction(&mut db, async |tx| load_session(tx, store, 101).await)
        .await
        .unwrap();
    let s1_closed = transaction(&mut db, async |tx| {
        close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id: 101,
                expected_revision: s1_after.revision(),
                actor: 7,
                at_ms: t0 + 10_000,
                closed_local_day: "2026-03-09",
                counted_cash_minor: Some(5_200),
                closing_note: Some("One open partial"),
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(s1_closed.open_partial_count, 1);

    let s1_arch = transaction(&mut db, async |tx| {
        prepare_and_archive(
            tx,
            store,
            register_id,
            101,
            "z-close",
            7,
            t0 + 11_000,
            b"S1 Z-CLOSE".to_vec(),
        )
        .await
    })
    .await
    .unwrap();
    // C6: Session 101 holds only an unfinished partial capture; completed gross_sales_minor is 0.
    assert_eq!(s1_arch.summary.gross_sales_minor, 0);
    assert_eq!(s1_arch.summary.tenders.len(), 1);
    assert_eq!(s1_arch.summary.tenders[0].tender_code, "cash");
    assert_eq!(s1_arch.summary.tenders[0].captures_minor, 200);

    let s1_ev_before = transaction(&mut db, async |tx| {
        evidence::load(
            tx,
            evidence::Key::RegisterClose {
                store,
                register: register_id,
                report: "z-close",
                session: 101,
            },
        )
        .await
        .map_err(Error::Evidence)
    })
    .await
    .unwrap()
    .unwrap();

    // Open session #2 and complete Sale A (remaining 600 card).
    let s2 = transaction(&mut db, async |tx| {
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 102,
                config: &cfg,
                actor: 7,
                at_ms: t0 + 20_000,
                local_day: "2026-03-09",
                opening_float_minor: Some(5_000),
                request_key: "s102-open",
            },
        )
        .await
    })
    .await
    .unwrap();

    let labels = transaction(&mut db, async |tx| {
        orders::purchase_labels(tx, order_id, 0).await
    })
    .await
    .unwrap();
    assert_eq!(labels[0].1.name, format!("Item {variant}"));
    let settle = async |db: &mut PgConnection| {
        transaction(db, async |tx| {
            complete_partial_sale::<Cad, i64, _, _>(
                tx,
                &CompletePartialRequest {
                    store,
                    session_id: s2.id(),
                    order_id,
                    currency: Cad,
                    expected_order_revision: 1,
                    remaining_entries: &[TenderSplitEntry {
                        tender_code: "card".into(),
                        amount_minor: 500,
                        external_ref: Some("TERM-600".into()),
                        gift_card_digest: None,
                        payment_id: payment + 3,
                    }],
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 10,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: t0 + 21_000,
                    },
                    request_key: if erase {
                        "sale-erased-complete"
                    } else {
                        "sale-60001-complete"
                    },
                    unit: PhantomData,
                },
                &coupons,
                &gift_cards,
            )
            .await
        })
        .await
        .unwrap()
    };
    let completed_a = if erase {
        // Start settlement on a second connection with the erasure still
        // uncommitted. It must respect the order lock and the tombstone.
        let mut other = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        let mut tx = other.begin().await.unwrap();
        assert_eq!(
            orders::export_buyer_assignments(&mut tx, store, 778)
                .await
                .unwrap()[0]
                .order_id,
            order_id
        );
        orders::erase_order_personal_data(&mut tx, store, Some(778), None, 0, t0 + 20_000)
            .await
            .unwrap();
        let (result, commit) = tokio::join!(biased; settle(&mut db), tx.commit());
        commit.unwrap();
        result
    } else {
        settle(&mut db).await
    };
    assert_eq!(completed_a.state, SaleState::Completed);
    if erase {
        assert!(settle(&mut db).await.replayed);
        assert!(personal_sale(&mut db, store, 778, order_id).await.is_none());
        assert!(sale_a(&mut db, 1).await.is_err());
        return;
    }
    assert!(sale_a(&mut db, 1).await.unwrap().replayed);
    assert!(sale_a(&mut db, 0).await.is_err());
    assert!(personal_sale(&mut db, store, 777, 60_001).await.is_none());
    let purchase = personal_sale(&mut db, store, 778, 60_001).await.unwrap();
    assert_counter_history(&mut db, store, 778, 60_001, variant).await;
    assert_eq!(purchase.status, orders::OrderStatus::Completed);
    assert_eq!(purchase.gross_minor, 900);
    assert_eq!(purchase.balance_minor, 0);

    // Session #1 archived Z-close remains byte-identical.
    let s1_ev_after = transaction(&mut db, async |tx| {
        evidence::load(
            tx,
            evidence::Key::RegisterClose {
                store,
                register: register_id,
                report: "z-close",
                session: 101,
            },
        )
        .await
        .map_err(Error::Evidence)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(s1_ev_before.facts, s1_ev_after.facts);
    assert_eq!(s1_ev_before.document, s1_ev_after.document);

    // Tender #1 stays attributed to session #1; tender #2 (card) and captured gc_a move to session #2.
    let t1_session: i64 = sqlx::query_scalar(
        "SELECT session_id FROM baskrel_pos.sale_tenders WHERE store_id = $1 AND payment_id = 600001",
    )
    .bind(store as i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    let t2_session: i64 = sqlx::query_scalar(
        "SELECT session_id FROM baskrel_pos.sale_tenders WHERE store_id = $1 AND payment_id = 600003",
    )
    .bind(store as i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(t1_session, 101);
    assert_eq!(t2_session, 102);

    // Coupon committed, gift card captured (balance 300, held 0).
    let gc_a_bal: (i64, i64) = sqlx::query_as(
        "SELECT balance_minor, held_minor FROM pos_test_gift_cards WHERE digest = $1",
    )
    .bind(gc_a.as_slice())
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(gc_a_bal, (300, 0));

    // Sale B (order 60002): cash 400 captured + gc_b 200 held + coupon 72 reserved -> abort cleanly!
    let rule_72 = Rule::new(72, Cad, Benefit::Percent(1_000));
    coupons.register_rule(store, &rule_72, 1, true);
    let mut ctx_72 = ctx_71;
    ctx_72.now = (t0 + 25_000).div_euclid(1_000);
    let (basket_b, order_b, meta_b) = make_coupon_order(102, t0 + 25_000, 72);
    transaction(&mut db, async |tx| save_basket(tx, &basket_b, None).await)
        .await
        .unwrap();
    let res_b = transaction(&mut db, async |tx| {
        commit_customer_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s2.id(),
                basket_id: Some(102),
                expected_basket_revision: Some(basket_b.revision()),
                order_id: 60_002,
                order_number: None,
                order: &order_b,
                line_metadata: &meta_b,
                channel: "pos",
                stock_lines: &stock_a,
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 72,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_72, &ctx_72)),
                tier_purchase: None,
                entries: &[
                    TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 400,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 600_011,
                    },
                    TenderSplitEntry {
                        tender_code: "gift_card".into(),
                        amount_minor: 200,
                        external_ref: None,
                        gift_card_digest: Some(gc_b),
                        payment_id: 600_012,
                    },
                ],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 25_000,
                },
                request_key: "sale-60002",
            },
            &orders::LineChoices::from([(1, None)]),
            &buyers[1],
            permit(60_002, 102),
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(res_b.state, SaleState::OpenPartial);

    let aborted = transaction(&mut db, async |tx| {
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: s2.id(),
                order_id: 60_002,
                currency: Cad,
                expected_order_revision: 1,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[CapturedRefundId {
                    capture_payment_id: 600_011,
                    refund_payment_id: 600_021,
                }],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 26_000,
                },
                request_key: "sale-60002-abort",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            Some(abort_paid_permit(
                store,
                register_id,
                s2.id(),
                1,
                60_002,
                400,
                vec![(600_011, "cash".into(), 400, 400)],
                7,
            )),
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(aborted.state, SaleState::Aborted);
    assert_eq!(
        aborted.stock_state,
        Some(baskrel_inventory::State::Released)
    );

    // Replaying abort_partial_sale with a different session_id fails closed with Conflict.
    let abort_wrong_session = transaction(&mut db, async |tx| {
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: s1.id(),
                order_id: 60_002,
                currency: Cad,
                expected_order_revision: 1,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[CapturedRefundId {
                    capture_payment_id: 600_011,
                    refund_payment_id: 600_021,
                }],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 26_000,
                },
                request_key: "sale-60002-abort",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            Some(abort_paid_permit(
                store,
                register_id,
                s1.id(),
                1,
                60_002,
                400,
                vec![(600_011, "cash".into(), 400, 400)],
                7,
            )),
        )
        .await
    })
    .await;
    assert!(matches!(abort_wrong_session, Err(Error::Conflict)));

    // Order B was cancelled BEFORE refund (avoiding ExcessRefund) and ends Cancelled & Settled.
    let order_b_final = transaction(&mut db, async |tx| {
        orders::load::<Cad, i64>(tx, 60_002, Cad).await
    })
    .await
    .unwrap();
    assert_eq!(order_b_final.status(), OrderStatus::Cancelled);
    assert!(personal_sale(&mut db, store, 778, 60_002).await.is_none());
    assert_eq!(order_b_final.totals().gross.minor, 0);
    assert_eq!(order_b_final.balance(), OrderBalance::Settled);

    // Gift card B hold released; coupon 72 released.
    let gc_b_bal: (i64, i64) = sqlx::query_as(
        "SELECT balance_minor, held_minor FROM pos_test_gift_cards WHERE digest = $1",
    )
    .bind(gc_b.as_slice())
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(gc_b_bal, (500, 0));
    let coupon_72: String = sqlx::query_scalar(
        "SELECT state FROM pos_test_coupon_usage WHERE store_id = $1 AND order_id = $2",
    )
    .bind(store as i64)
    .bind(60_002_i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(coupon_72, "released");
    let key = StockKey { location, variant };
    let stock = stock::availability(&mut db, "pos", &[key]).await.unwrap();
    assert_eq!(stock[&key].on_hand.thousandths, 9_000);
    assert_eq!(stock[&key].held.thousandths, 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn counter_shortfall_protects_web_hold_and_post_capture_return_reclassifies_without_mutating_z_close()
 {
    let mut db = connect_all().await;
    let store = 1003;
    let register_id = 1;
    let location = 1;
    let variant = 5003;
    let key = StockKey { location, variant };
    let cfg = register_cfg(store, register_id);
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let t0 = 1_773_100_000_000_i64;

    // Seed 1 unit and reserve it for a web order (on_hand = 1, reserved = 1).
    let s1 = transaction(&mut db, async |tx| {
        stock::load_opening(tx, &[Quantity::from_thousandths(1_000, key)])
            .await
            .unwrap();
        let now: i64 =
            sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
                .fetch_one(&mut **tx)
                .await?;
        stock::reserve(
            tx,
            "pos-web-hold-1",
            "web",
            now + 600_000,
            &[Quantity::from_thousandths(1_000, key)],
        )
        .await
        .unwrap();
        register_device(tx, &cfg).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 201,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-03-10",
                opening_float_minor: Some(2_000),
                request_key: "s201-open",
            },
        )
        .await
    })
    .await
    .unwrap();

    // Walk-in POS commits with explicit ShortfallOverride.
    let mut b = CounterBasket::new(1, store, register_id).unwrap();
    b.add_line(BasketLine {
        line_id: 1,
        description: "Last box".into(),
        quantity_units: 1,
        kind: BasketLineKind::Catalog {
            product_id: variant as u64,
            variant_id: variant as u64,
            sku: "LAST".into(),
            label: "Last".into(),
            unit_price_minor: 800,
            tax_class: "exempt".into(),
            categories: vec![],
            on_sale: false,
            eligible: true,
            unit_id: 1,
        },
    })
    .unwrap();
    let q =
        quote_basket::<Cad, i64>(&b, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None).unwrap();
    let meta = metadata_from_quote(&q.line_metadata);
    let order = Order::new(
        q.cart_quote.clone(),
        Stamp {
            actor: 7,
            at_ms: t0 + 1_000,
        },
    )
    .unwrap();

    let stock_expires_ms = db_now_ms(&mut db).await + 600_000;
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 70_001,
                order_number: None,
                order: &order,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key),
                }],
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[ShortfallOverride {
                    line_id: 1,
                    reason: "Found unrecorded shelf unit".into(),
                }],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 800,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 700_001,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_000,
                },
                request_key: "sale-70001",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();

    // Web hold remains intact: on_hand = 1, available = 0.
    let avail = stock::availability(&mut db, "web", &[key]).await.unwrap();
    assert_eq!(avail[&key].on_hand.thousandths, 1_000);
    assert_eq!(avail[&key].available.thousandths, 0);

    // Reclassify cash capture -> external card (append-only); reject reclassifying gift card.
    transaction(&mut db, async |tx| {
        reclassify_tender(
            tx,
            &ReclassifyRequest {
                store,
                order_id: 70_001,
                reclassification: &TenderReclassification {
                    id: 1,
                    payment_id: 700_001,
                    from_tender_code: "cash".into(),
                    to_tender_code: "card".into(),
                    amount_minor: 800,
                    reason: "Operator selected wrong key".into(),
                    actor: 7,
                    at_ms: t0 + 2_000,
                },
                catalog: &catalog,
                request_key: "reclass-1",
            },
            reclassify_permit(
                store,
                register_id,
                s1.id(),
                2,
                70_001,
                700_001,
                "cash",
                "card",
                800,
                7,
            ),
        )
        .await
    })
    .await
    .unwrap();

    let bad_reclass = transaction(&mut db, async |tx| {
        reclassify_tender(
            tx,
            &ReclassifyRequest {
                store,
                order_id: 70_001,
                reclassification: &TenderReclassification {
                    id: 2,
                    payment_id: 700_001,
                    from_tender_code: "cash".into(),
                    to_tender_code: "gift_card".into(),
                    amount_minor: 100,
                    reason: "Invalid target".into(),
                    actor: 7,
                    at_ms: t0 + 2_500,
                },
                catalog: &catalog,
                request_key: "reclass-bad",
            },
            reclassify_permit(
                store,
                register_id,
                s1.id(),
                2,
                70_001,
                700_001,
                "cash",
                "gift_card",
                100,
                7,
            ),
        )
        .await
    })
    .await;
    assert!(matches!(
        bad_reclass,
        Err(Error::Pos(baskrel_pos::Error::NotReclassifiable))
    ));

    // Close session and archive Z-close.
    let s1_now = transaction(&mut db, async |tx| load_session(tx, store, 201).await)
        .await
        .unwrap();
    let archived_201 = transaction(&mut db, async |tx| {
        close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id: 201,
                expected_revision: s1_now.revision(),
                actor: 7,
                at_ms: t0 + 5_000,
                closed_local_day: "2026-03-10",
                counted_cash_minor: Some(2_800),
                closing_note: None,
            },
        )
        .await?;
        prepare_and_archive(
            tx,
            store,
            register_id,
            201,
            "z-close",
            7,
            t0 + 6_000,
            b"CLOSE-201".to_vec(),
        )
        .await
    })
    .await
    .unwrap();
    // I6: Z-close reflects the append-only reclassification (cash 0, card 800).
    let card_bucket = archived_201
        .summary
        .tenders
        .iter()
        .find(|t| t.tender_code == "card")
        .unwrap();
    assert_eq!(card_bucket.net_minor, 800);
    let cash_bucket = archived_201
        .summary
        .tenders
        .iter()
        .find(|t| t.tender_code == "cash")
        .unwrap();
    assert_eq!(cash_bucket.net_minor, 0);

    let z_before = transaction(&mut db, async |tx| {
        evidence::load(
            tx,
            evidence::Key::RegisterClose {
                store,
                register: register_id,
                report: "z-close",
                session: 201,
            },
        )
        .await
        .map_err(Error::Evidence)
    })
    .await
    .unwrap()
    .unwrap();

    // Post-close return (Decision 006, ReturnDisposition::Discard) appends variance without mutating Z-close.
    let ret = transaction(&mut db, async |tx| {
        let receipt = return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: 201,
                order_id: 70_001,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Discard,
                expected_order_revision: 2,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[700_011],
                variance_ids: &[901],
                variance_reason: Some("Post-close damaged return"),
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 7_000,
                },
                request_key: "ret-70001",
            },
            &gift_cards,
            return_permit_with_cutoff(
                store,
                register_id,
                201,
                2,
                70_001,
                1,
                1_000,
                ReturnDisposition::Discard,
                800,
                true,
                Some("Post-close damaged return"),
                vec![(700_001, "cash".into(), 800, 800)],
                7,
            ),
            |_line_id, _unit| key,
        )
        .await?;
        assert_eq!(receipt.post_close_variances.len(), 1);
        append_variance_evidence(tx, &receipt.post_close_variances[0], b"VAR-901".to_vec()).await?;
        Ok::<_, Error>(receipt)
    })
    .await
    .unwrap();
    assert_eq!(ret.post_close_variances[0].delta_minor, -800);

    // Z-close bytes remain untouched; variance evidence exists; reconciliation reports Discrepancy.
    let z_after = transaction(&mut db, async |tx| {
        evidence::load(
            tx,
            evidence::Key::RegisterClose {
                store,
                register: register_id,
                report: "z-close",
                session: 201,
            },
        )
        .await
        .map_err(Error::Evidence)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(z_before.facts, z_after.facts);
    assert_eq!(z_before.document, z_after.document);

    let daily = DailyCompletionSummary {
        store,
        currency: "CAD".into(),
        day: "2026-03-10".into(),
        start_ms: t0,
        end_ms: t0 + 5_000,
        gross_completed_minor: 800,
        refunds_minor: 0,
        tenders: vec![TenderBucketTotal {
            tender_code: "card".into(),
            captures_minor: 800,
            refunds_minor: 0,
            net_minor: 800,
        }],
    };
    let recon = transaction(&mut db, async |tx| {
        build_reconciliation(tx, store, "z-close", "2026-03-10", &daily).await
    })
    .await
    .unwrap();
    assert_eq!(recon.status, ReconciliationStatus::Discrepancy);
    assert_eq!(recon.post_close_variance_minor, -800);

    // Standalone record_post_close_variance accepts closed sessions idempotently with confirmed permit.
    let s1_closed_rev = transaction(&mut db, async |tx| load_session(tx, store, 201).await)
        .await
        .unwrap()
        .revision();
    let explicit_var = PostCloseVariance {
        id: 902,
        store,
        register_id,
        session_id: 201,
        order_id: None,
        tender_code: None,
        delta_minor: 50,
        reason: "Found stray coin".into(),
        recorded_by: 7,
        at_ms: t0 + 8_000,
    };
    let saved = transaction(&mut db, async |tx| {
        record_post_close_variance(
            tx,
            &explicit_var,
            *b"CAD",
            None,
            None,
            "var-902",
            variance_permit(store, register_id, 201, s1_closed_rev, None, None, 50, 7),
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(saved, explicit_var);
}

struct TestVerifier;
impl Verifier for TestVerifier {
    type Proof = Challenge;
    fn verify(&self, challenge: Challenge, proof: &Challenge) -> bool {
        challenge == *proof
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn enforces_lock_order_isolation_replay_parity_and_access_revocation() {
    let mut db = connect_all().await;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let store = 1004;
    let register_id = 1;
    let location = 1;
    let variant = 5004;
    let key = StockKey { location, variant };
    let cfg = register_cfg(store, register_id);
    let catalog = tender_catalog();
    let t0 = 1_773_200_000_000_i64;

    // 1. Reject running outside READ COMMITTED (Error::Isolation).
    let mut rr_tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *rr_tx)
        .await
        .unwrap();
    let iso_err = register_device(&mut rr_tx, &cfg).await;
    assert!(matches!(iso_err, Err(Error::Isolation)));
    rr_tx.rollback().await.unwrap();

    // Seed register, session, stock, and gift cards.
    let s1 = transaction(&mut db, async |tx| {
        stock::load_opening(tx, &[Quantity::from_thousandths(10_000, key)])
            .await
            .unwrap();
        register_device(tx, &cfg).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 301,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-03-11",
                opening_float_minor: Some(5_000),
                request_key: "s301-open",
            },
        )
        .await
    })
    .await
    .unwrap();

    // 2. Replay parity mismatch between coupon_usage and orders returns Error::Conflict and rolls back.
    let bad_coupons = FakeCouponUsage::default();
    bad_coupons
        .force_reserve_replayed
        .store(true, Ordering::SeqCst);
    let gift_cards = FakeGiftCards::default();
    let mut b = CounterBasket::new(301, store, register_id).unwrap();
    b.add_line(catalog_line(1, variant as u64, 500, 1)).unwrap();
    b.set_coupon(99).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b, None).await)
        .await
        .unwrap();
    let rule_99 = Rule::new(99, Cad, Benefit::Percent(1_000));
    bad_coupons.register_rule(store, &rule_99, 1, true);
    let ctx_99 = Context {
        now: (t0 + 1_000).div_euclid(1_000),
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(500, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let q = quote_basket::<Cad, i64>(
        &b,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&rule_99, &ctx_99)),
    )
    .unwrap();
    let meta = metadata_from_quote(&q.line_metadata);
    let order = Order::new(
        q.cart_quote.clone(),
        Stamp {
            actor: 7,
            at_ms: t0 + 1_000,
        },
    )
    .unwrap();

    let stock_exp_dur = db_now_ms(&mut db).await + 900_000;
    let mismatch = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(301),
                expected_basket_revision: Some(b.revision()),
                order_id: 80_001,
                order_number: None,
                order: &order,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp_dur,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 99,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_99, &ctx_99)),
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 450,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 800_001,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_000,
                },
                request_key: "sale-80001-mismatch",
            },
            &bad_coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(mismatch, Err(Error::Conflict)));

    let rolled_back_orders: i64 =
        sqlx::query_scalar("SELECT count(*) FROM baskrel_orders.orders WHERE order_id = 80001")
            .fetch_one(&mut db)
            .await
            .unwrap();
    let rolled_back_sales: i64 =
        sqlx::query_scalar("SELECT count(*) FROM baskrel_pos.sales WHERE order_id = 80001")
            .fetch_one(&mut db)
            .await
            .unwrap();
    assert_eq!(rolled_back_orders, 0);
    assert_eq!(rolled_back_sales, 0);

    // 3. Real durable authorization integration: execute return_pos_line AND reclassify_tender
    //    through baskrel_access_postgres::run + execute using DurablePosCommand, asserting both
    //    committed execution and revoked-session failure with zero DB side effects.
    let mut b_dur = CounterBasket::new(1, store, register_id).unwrap();
    b_dur
        .add_line(catalog_line(1, variant as u64, 800, 1))
        .unwrap();
    let q_dur =
        quote_basket::<Cad, i64>(&b_dur, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
    let meta_dur = metadata_from_quote(&q_dur.line_metadata);
    let ord_dur = Order::new(
        q_dur.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 1_500,
        },
    )
    .unwrap();
    let no_coupons_dur = FakeCouponUsage::default();
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 80_002,
                order_number: None,
                order: &ord_dur,
                line_metadata: &meta_dur,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp_dur,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 800,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 800_011,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_500,
                },
                request_key: "sale-80002-dur",
            },
            &no_coupons_dur,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();

    let admin = Actor {
        store,
        client: 1,
        person: 2,
        profile: Profile::Admin,
    };
    let manager = Actor {
        store,
        client: 2,
        person: 3,
        profile: Profile::Staff(1),
    };
    let clerk = Actor {
        store,
        client: 3,
        person: 4,
        profile: Profile::Staff(1),
    };
    let all_grants = [
        DurablePosPermission(PosPermission::TenderReclassify),
        DurablePosPermission(PosPermission::ProcessReturn),
    ];
    baskrel_access_postgres::bootstrap(
        &mut db,
        Access::<DurablePosCommand, TestVerifier>::bootstrap(
            store,
            2,
            all_grants,
            store as u128,
            TestVerifier,
        ),
    )
    .await
    .unwrap();
    let reclass_op = DurablePosCommand {
        command_id: 501,
        command: PosCommand {
            permission: PosPermission::TenderReclassify,
            store,
            register_id,
            session_id: s1.id(),
            expected_revision: 2,
            order_id: Some(80_002),
            amount_minor: Some(800),
            effect: Some(PosCommandEffect::Reclassify {
                original_payment_id: 800_011,
                from_tender_code: "cash".into(),
                to_tender_code: "card".into(),
                amount_minor: 800,
                currency: *b"CAD",
                post_close: false,
            }),
        },
    };
    let return_op = DurablePosCommand {
        command_id: 502,
        command: PosCommand {
            permission: PosPermission::ProcessReturn,
            store,
            register_id,
            session_id: s1.id(),
            expected_revision: 2,
            order_id: Some(80_002),
            amount_minor: Some(800),
            effect: Some(PosCommandEffect::Return {
                line_id: 1,
                quantity_thousandths: 1_000,
                disposition: PosReturnDisposition::Restock,
                currency: *b"CAD",
                post_close: false,
                variance_reason: None,
                refunds: vec![(800_011, "cash".into(), 800, 800)],
            }),
        },
    };
    let revoked_return_op = DurablePosCommand {
        command_id: 503,
        ..return_op.clone()
    };
    let (mgr_session, mgr_reclass_ch, mgr_ret_ch, clerk_session, clerk_ch) =
        baskrel_access_postgres::run(
            &mut db,
            store,
            TestVerifier,
            async |_, access: &mut Access<DurablePosCommand, TestVerifier>| {
                let admin_session = access.sign_in(admin, t0, t0 + 100_000)?;
                let create_req =
                    Request::Manage(Change::Create(1, all_grants.into_iter().collect()));
                let c1 = access.propose(admin_session, t0 + 1, t0 + 50_000, create_req.clone())?;
                access.confirm(admin_session, t0 + 2, c1, &c1, create_req)?;
                let assign_mgr = Request::Manage(Change::Assign(manager.person, Profile::Staff(1)));
                let c2 = access.propose(admin_session, t0 + 3, t0 + 50_000, assign_mgr.clone())?;
                access.confirm(admin_session, t0 + 4, c2, &c2, assign_mgr)?;
                let assign_clerk = Request::Manage(Change::Assign(clerk.person, Profile::Staff(1)));
                let c3 =
                    access.propose(admin_session, t0 + 5, t0 + 50_000, assign_clerk.clone())?;
                access.confirm(admin_session, t0 + 6, c3, &c3, assign_clerk)?;
                let mgr_session = access.sign_in(manager, t0 + 7, t0 + 100_000)?;
                let mgr_reclass_ch = access.propose(
                    mgr_session,
                    t0 + 8,
                    t0 + 50_000,
                    Request::Perform(reclass_op.clone()),
                )?;
                let mgr_ret_ch = access.propose(
                    mgr_session,
                    t0 + 9,
                    t0 + 50_000,
                    Request::Perform(return_op.clone()),
                )?;
                let clerk_session = access.sign_in(clerk, t0 + 10, t0 + 100_000)?;
                let clerk_ch = access.propose(
                    clerk_session,
                    t0 + 11,
                    t0 + 50_000,
                    Request::Perform(revoked_return_op.clone()),
                )?;
                let revoke_req = Request::Manage(Change::Revoke(clerk.person, Profile::Staff(1)));
                let c4 = access.propose(admin_session, t0 + 12, t0 + 50_000, revoke_req.clone())?;
                access.confirm(admin_session, t0 + 13, c4, &c4, revoke_req)?;
                Ok((
                    mgr_session,
                    mgr_reclass_ch,
                    mgr_ret_ch,
                    clerk_session,
                    clerk_ch,
                ))
            },
        )
        .await
        .unwrap();

    // Execute reclassify_tender via durable execute (commits!).
    let reclass_delivery = baskrel_access_postgres::run(
        &mut db,
        store,
        TestVerifier,
        async |tx, access: &mut Access<DurablePosCommand, TestVerifier>| {
            let live = access.resume(mgr_session.actor(), mgr_session.key())?;
            baskrel_access_postgres::execute(
                tx,
                access,
                Confirmation {
                    session: live,
                    challenge: mgr_reclass_ch.key(),
                    proof: &mgr_reclass_ch,
                    now_ms: t0 + 14,
                    current: reclass_op.clone(),
                },
                async |tx, permit| {
                    reclassify_tender(
                        tx,
                        &ReclassifyRequest {
                            store,
                            order_id: 80_002,
                            reclassification: &TenderReclassification {
                                id: 501,
                                payment_id: 800_011,
                                from_tender_code: "cash".into(),
                                to_tender_code: "card".into(),
                                amount_minor: 800,
                                reason: "Durable reclass".into(),
                                actor: manager.person,
                                at_ms: t0 + 1_600,
                            },
                            catalog: &catalog,
                            request_key: "dur-reclass-501",
                        },
                        permit,
                    )
                    .await
                    .map_err(|_| baskrel_access_postgres::Error::Invalid)?;
                    Ok(())
                },
            )
            .await
        },
    )
    .await
    .unwrap();
    assert_eq!(
        reclass_delivery,
        baskrel_access_postgres::Delivery::Committed
    );
    let reclass_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_pos.tender_reclassifications
         WHERE store_id = $1 AND request_key = 'dur-reclass-501'",
    )
    .bind(store as i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(reclass_count, 1);

    // Revoked clerk fails closed executing return_pos_line with zero DB side effects!
    let access_err = baskrel_access_postgres::run(
        &mut db,
        store,
        TestVerifier,
        async |tx, access: &mut Access<DurablePosCommand, TestVerifier>| {
            let live = access.resume(clerk_session.actor(), clerk_session.key())?;
            baskrel_access_postgres::execute(
                tx,
                access,
                Confirmation {
                    session: live,
                    challenge: clerk_ch.key(),
                    proof: &clerk_ch,
                    now_ms: t0 + 15,
                    current: revoked_return_op.clone(),
                },
                async |tx, permit| {
                    return_pos_line(
                        tx,
                        &PosReturnRequest {
                            store,
                            session_id: s1.id(),
                            order_id: 80_002,
                            currency: Cad,
                            line_id: 1,
                            quantity: Quantity::from_thousandths(1_000, 1_i64),
                            disposition: ReturnDisposition::Restock,
                            expected_order_revision: 2,
                            expected_stock_revision: 0,
                            catalog: &catalog,
                            refund_payment_ids: &[800_012],
                            variance_ids: &[],
                            variance_reason: None,
                            base_command_id: 10,
                            stamp: Stamp {
                                actor: clerk.person,
                                at_ms: t0 + 1_700,
                            },
                            request_key: "dur-ret-revoked",
                        },
                        &gift_cards,
                        permit,
                        |_l, _u| key,
                    )
                    .await
                    .map_err(|_| baskrel_access_postgres::Error::Invalid)?;
                    Ok(())
                },
            )
            .await
        },
    )
    .await;
    assert!(matches!(
        access_err,
        Err(baskrel_access_postgres::Error::Denied(_))
    ));
    let revoked_ret_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_pos.return_receipts
         WHERE store_id = $1 AND request_key = 'dur-ret-revoked'",
    )
    .bind(store as i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(revoked_ret_count, 0);

    // Authorized manager executes return_pos_line via durable execute (commits!).
    let ret_delivery = baskrel_access_postgres::run(
        &mut db,
        store,
        TestVerifier,
        async |tx, access: &mut Access<DurablePosCommand, TestVerifier>| {
            let live = access.resume(mgr_session.actor(), mgr_session.key())?;
            baskrel_access_postgres::execute(
                tx,
                access,
                Confirmation {
                    session: live,
                    challenge: mgr_ret_ch.key(),
                    proof: &mgr_ret_ch,
                    now_ms: t0 + 16,
                    current: return_op.clone(),
                },
                async |tx, permit| {
                    return_pos_line(
                        tx,
                        &PosReturnRequest {
                            store,
                            session_id: s1.id(),
                            order_id: 80_002,
                            currency: Cad,
                            line_id: 1,
                            quantity: Quantity::from_thousandths(1_000, 1_i64),
                            disposition: ReturnDisposition::Restock,
                            expected_order_revision: 2,
                            expected_stock_revision: 0,
                            catalog: &catalog,
                            refund_payment_ids: &[800_013],
                            variance_ids: &[],
                            variance_reason: None,
                            base_command_id: 20,
                            stamp: Stamp {
                                actor: manager.person,
                                at_ms: t0 + 1_800,
                            },
                            request_key: "dur-ret-502",
                        },
                        &gift_cards,
                        permit,
                        |_l, _u| key,
                    )
                    .await
                    .map_err(|_| baskrel_access_postgres::Error::Invalid)?;
                    Ok(())
                },
            )
            .await
        },
    )
    .await
    .unwrap();
    assert_eq!(ret_delivery, baskrel_access_postgres::Delivery::Committed);
    let committed_ret_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_pos.return_receipts
         WHERE store_id = $1 AND request_key = 'dur-ret-502'",
    )
    .bind(store as i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(committed_ret_count, 1);

    // 4. Concurrent multi-card checkouts [digest_b, digest_a] vs [digest_a, digest_b]
    //    across DISTINCT registers, DISTINCT sessions, DISJOINT inventory, and SHARED gift cards
    //    (plus reversed payment IDs [B, A] vs [A, B]) complete without deadlock.
    let reg_10 = 10_u64;
    let reg_11 = 11_u64;
    let cfg_10 = register_cfg(store, reg_10);
    let cfg_11 = register_cfg(store, reg_11);
    let var_c1 = 50_010_i64;
    let var_c2 = 50_011_i64;
    let key_c1 = StockKey {
        location,
        variant: var_c1,
    };
    let key_c2 = StockKey {
        location,
        variant: var_c2,
    };
    transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[
                Quantity::from_thousandths(5_000, key_c1),
                Quantity::from_thousandths(5_000, key_c2),
            ],
        )
        .await
        .unwrap();
        register_device(tx, &cfg_10).await?;
        register_device(tx, &cfg_11).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 302,
                config: &cfg_10,
                actor: 7,
                at_ms: t0 + 100,
                local_day: "2026-03-11",
                opening_float_minor: Some(1_000),
                request_key: "s302-open",
            },
        )
        .await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 303,
                config: &cfg_11,
                actor: 7,
                at_ms: t0 + 100,
                local_day: "2026-03-11",
                opening_float_minor: Some(1_000),
                request_key: "s303-open",
            },
        )
        .await
    })
    .await
    .unwrap();

    let gc_a = digest(0xA1);
    let gc_b = digest(0xB2);
    FakeGiftCards::seed(&mut db, 11, store, gc_a, 1_000).await;
    FakeGiftCards::seed(&mut db, 12, store, gc_b, 1_000).await;
    let concurrent_cards = FakeGiftCards::default();
    let no_coupons = FakeCouponUsage::default();
    let make_item_order = |reg: u64, var: i64| {
        let mut bx = CounterBasket::new(1, store, reg).unwrap();
        bx.add_line(catalog_line(1, var as u64, 500, 1)).unwrap();
        let qx = quote_basket::<Cad, i64>(&bx, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
        let mx = metadata_from_quote(&qx.line_metadata);
        (
            Order::new(
                qx.cart_quote,
                Stamp {
                    actor: 7,
                    at_ms: t0 + 5_000,
                },
            )
            .unwrap(),
            mx,
        )
    };
    let (order_c1, meta_1) = make_item_order(reg_10, var_c1);
    let (order_c2, meta_2) = make_item_order(reg_11, var_c2);
    let stock_exp = db_now_ms(&mut db).await + 600_000;

    let mut db1 = PgConnection::connect(&url).await.unwrap();
    let mut db2 = PgConnection::connect(&url).await.unwrap();
    let cat_1 = catalog.clone();
    let cat_2 = catalog.clone();
    let cards_1 = concurrent_cards.clone();
    let cards_2 = concurrent_cards.clone();
    let coup_1 = no_coupons.clone();
    let coup_2 = no_coupons.clone();

    let (r1, r2) = tokio::join!(
        async move {
            transaction(&mut db1, async |tx| {
                commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: reg_10,
                        session_id: 302,
                        basket_id: None,
                        expected_basket_revision: None,
                        order_id: 80_011,
                        order_number: None,
                        order: &order_c1,
                        line_metadata: &meta_1,
                        channel: "pos",
                        stock_lines: &[StockLine {
                            line_id: 1,
                            stock: Quantity::from_thousandths(1_000, key_c1),
                        }],
                        bundle_lines: &[],
                        stock_expires_ms: stock_exp,
                        shortfall_overrides: &[],
                        coupon: None,
                        coupon_rule: None,
                        tier_purchase: None,
                        entries: &[
                            TenderSplitEntry {
                                tender_code: "gift_card".into(),
                                amount_minor: 250,
                                external_ref: None,
                                gift_card_digest: Some(gc_b),
                                payment_id: 800_102,
                            },
                            TenderSplitEntry {
                                tender_code: "gift_card".into(),
                                amount_minor: 250,
                                external_ref: None,
                                gift_card_digest: Some(gc_a),
                                payment_id: 800_101,
                            },
                        ],
                        catalog: &cat_1,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 1,
                        stamp: Stamp {
                            actor: 7,
                            at_ms: t0 + 5_000,
                        },
                        request_key: "sale-80011",
                    },
                    &coup_1,
                    &cards_1,
                    &DenyAllBundles,
                    NO_PERMIT,
                )
                .await
            })
            .await
        },
        async move {
            transaction(&mut db2, async |tx| {
                commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: reg_11,
                        session_id: 303,
                        basket_id: None,
                        expected_basket_revision: None,
                        order_id: 80_012,
                        order_number: None,
                        order: &order_c2,
                        line_metadata: &meta_2,
                        channel: "pos",
                        stock_lines: &[StockLine {
                            line_id: 1,
                            stock: Quantity::from_thousandths(1_000, key_c2),
                        }],
                        bundle_lines: &[],
                        stock_expires_ms: stock_exp,
                        shortfall_overrides: &[],
                        coupon: None,
                        coupon_rule: None,
                        tier_purchase: None,
                        entries: &[
                            TenderSplitEntry {
                                tender_code: "gift_card".into(),
                                amount_minor: 250,
                                external_ref: None,
                                gift_card_digest: Some(gc_a),
                                payment_id: 800_201,
                            },
                            TenderSplitEntry {
                                tender_code: "gift_card".into(),
                                amount_minor: 250,
                                external_ref: None,
                                gift_card_digest: Some(gc_b),
                                payment_id: 800_202,
                            },
                        ],
                        catalog: &cat_2,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 1,
                        stamp: Stamp {
                            actor: 7,
                            at_ms: t0 + 5_000,
                        },
                        request_key: "sale-80012",
                    },
                    &coup_2,
                    &cards_2,
                    &DenyAllBundles,
                    NO_PERMIT,
                )
                .await
            })
            .await
        }
    );
    assert_eq!(r1.unwrap().state, SaleState::Completed);
    assert_eq!(r2.unwrap().state, SaleState::Completed);

    // Also verify reversed colliding payment_id sets [800_302, 800_301] vs [800_301, 800_302]
    // acquire identities in canonical ascending order without AB-BA deadlock (one succeeds, one fails cleanly).
    let (order_p1, meta_p1) = make_item_order(reg_10, var_c1);
    let (order_p2, meta_p2) = make_item_order(reg_11, var_c2);
    let mut db3 = PgConnection::connect(&url).await.unwrap();
    let mut db4 = PgConnection::connect(&url).await.unwrap();
    let cat_3 = catalog.clone();
    let cat_4 = catalog;
    let cards_3 = concurrent_cards.clone();
    let cards_4 = concurrent_cards.clone();
    let coup_3 = no_coupons.clone();
    let coup_4 = no_coupons;
    let (p1, p2) = tokio::join!(
        async move {
            transaction(&mut db3, async |tx| {
                commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: reg_10,
                        session_id: 302,
                        basket_id: None,
                        expected_basket_revision: None,
                        order_id: 80_013,
                        order_number: None,
                        order: &order_p1,
                        line_metadata: &meta_p1,
                        channel: "pos",
                        stock_lines: &[StockLine {
                            line_id: 1,
                            stock: Quantity::from_thousandths(1_000, key_c1),
                        }],
                        bundle_lines: &[],
                        stock_expires_ms: stock_exp,
                        shortfall_overrides: &[],
                        coupon: None,
                        coupon_rule: None,
                        tier_purchase: None,
                        entries: &[
                            TenderSplitEntry {
                                tender_code: "cash".into(),
                                amount_minor: 250,
                                external_ref: None,
                                gift_card_digest: None,
                                payment_id: 800_302,
                            },
                            TenderSplitEntry {
                                tender_code: "cash".into(),
                                amount_minor: 250,
                                external_ref: None,
                                gift_card_digest: None,
                                payment_id: 800_301,
                            },
                        ],
                        catalog: &cat_3,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 1,
                        stamp: Stamp {
                            actor: 7,
                            at_ms: t0 + 6_000,
                        },
                        request_key: "sale-80013",
                    },
                    &coup_3,
                    &cards_3,
                    &DenyAllBundles,
                    NO_PERMIT,
                )
                .await
            })
            .await
        },
        async move {
            transaction(&mut db4, async |tx| {
                commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: reg_11,
                        session_id: 303,
                        basket_id: None,
                        expected_basket_revision: None,
                        order_id: 80_014,
                        order_number: None,
                        order: &order_p2,
                        line_metadata: &meta_p2,
                        channel: "pos",
                        stock_lines: &[StockLine {
                            line_id: 1,
                            stock: Quantity::from_thousandths(1_000, key_c2),
                        }],
                        bundle_lines: &[],
                        stock_expires_ms: stock_exp,
                        shortfall_overrides: &[],
                        coupon: None,
                        coupon_rule: None,
                        tier_purchase: None,
                        entries: &[
                            TenderSplitEntry {
                                tender_code: "cash".into(),
                                amount_minor: 250,
                                external_ref: None,
                                gift_card_digest: None,
                                payment_id: 800_301,
                            },
                            TenderSplitEntry {
                                tender_code: "cash".into(),
                                amount_minor: 250,
                                external_ref: None,
                                gift_card_digest: None,
                                payment_id: 800_302,
                            },
                        ],
                        catalog: &cat_4,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 1,
                        stamp: Stamp {
                            actor: 7,
                            at_ms: t0 + 6_000,
                        },
                        request_key: "sale-80014",
                    },
                    &coup_4,
                    &cards_4,
                    &DenyAllBundles,
                    NO_PERMIT,
                )
                .await
            })
            .await
        }
    );
    assert_eq!(usize::from(p1.is_ok()) + usize::from(p2.is_ok()), 1);
    let p_err = p1.err().or(p2.err()).unwrap();
    assert!(!format!("{p_err:?}").contains("deadlock"));

    let bal_a: (i64, i64) = sqlx::query_as(
        "SELECT balance_minor, held_minor FROM pos_test_gift_cards WHERE digest = $1",
    )
    .bind(gc_a.as_slice())
    .fetch_one(&mut db)
    .await
    .unwrap();
    let bal_b: (i64, i64) = sqlx::query_as(
        "SELECT balance_minor, held_minor FROM pos_test_gift_cards WHERE digest = $1",
    )
    .bind(gc_b.as_slice())
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(bal_a, (500, 0));
    assert_eq!(bal_b, (500, 0));
    let observed = concurrent_cards.observed_orders.lock().unwrap();
    assert_eq!(observed.len(), 2);
    assert!(observed.iter().all(|order| order == &[gc_a, gc_b]));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn review_round_1_return_replay_rounding_zero_lock_order_shortfall_and_reconcile_filters() {
    let mut db = connect_all().await;
    let store = 1005;
    let register_id = 1;
    let location = 1;
    let variant_a = 5005_i64;
    let variant_b = 5006_i64;
    let key_a = StockKey {
        location,
        variant: variant_a,
    };
    let key_b = StockKey {
        location,
        variant: variant_b,
    };
    let cfg = register_cfg(store, register_id);
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let gc_a = digest(0x31);
    let gc_b = digest(0x42);
    let gc_c = digest(0x53);
    FakeGiftCards::seed(&mut db, 21, store, gc_a, 1_000).await;
    FakeGiftCards::seed(&mut db, 22, store, gc_b, 1_000).await;
    FakeGiftCards::seed(&mut db, 23, store, gc_c, 1_000).await;

    let t0 = 1_773_300_000_000_i64;
    let stock_expires_ms = db_now_ms(&mut db).await + 900_000;
    let s1 = transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[
                Quantity::from_thousandths(100_000, key_a),
                Quantity::from_thousandths(20_000, key_b),
            ],
        )
        .await
        .unwrap();
        register_device(tx, &cfg).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 501,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-03-12",
                opening_float_minor: None,
                request_key: "s501-open",
            },
        )
        .await
    })
    .await
    .unwrap();

    let make_catalog_order = |variant: i64, price_minor: i64, at_ms: i64| {
        let mut b = CounterBasket::new(1, store, register_id).unwrap();
        b.add_line(BasketLine {
            line_id: 1,
            description: "Item".into(),
            quantity_units: 1,
            kind: BasketLineKind::Catalog {
                product_id: variant as u64,
                variant_id: variant as u64,
                sku: format!("SKU-{variant}"),
                label: "Item".into(),
                unit_price_minor: price_minor,
                tax_class: "exempt".into(),
                categories: vec![],
                on_sale: false,
                eligible: true,
                unit_id: 1,
            },
        })
        .unwrap();
        let q = quote_basket::<Cad, i64>(&b, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
        let meta = metadata_from_quote(&q.line_metadata);
        (
            Order::new(q.cart_quote, Stamp { actor: 7, at_ms }).unwrap(),
            meta,
        )
    };

    // 1. Critical #2: 2¢ cash-only sale rounded down to 0¢ tendered inserts sale_tenders row.
    let (tiny_order, tiny_meta) = make_catalog_order(variant_a, 2, t0 + 1_000);
    let tiny_res = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 730_001,
                order_number: None,
                order: &tiny_order,
                line_metadata: &tiny_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 0,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 900_101,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::NearestIncrement { increment_minor: 5 },
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_000,
                },
                request_key: "sale-730001-tiny",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(tiny_res.state, SaleState::Completed);
    let tiny_row: (i64, i64, i64) = sqlx::query_as(
        "SELECT tendered_minor, applied_minor, rounding_delta_minor
         FROM baskrel_pos.sale_tenders WHERE store_id = $1 AND payment_id = 900101",
    )
    .bind(store as i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(tiny_row, (0, 2, -2));
    let tiny_persisted = transaction(&mut db, async |tx| {
        orders::load::<Cad, i64>(tx, 730_001, Cad).await
    })
    .await
    .unwrap();
    assert_eq!(tiny_persisted.totals().gross.minor, 2);
    assert_eq!(tiny_persisted.balance(), OrderBalance::Settled);

    // 2. Important #4: 2-stock-line shortfall sale is rejected upfront with Error::Invalid.
    let mut two_b = CounterBasket::new(1, store, register_id).unwrap();
    two_b
        .add_line(catalog_line(1, variant_a as u64, 500, 1))
        .unwrap();
    two_b
        .add_line(catalog_line(2, variant_b as u64, 500, 1))
        .unwrap();
    let two_q =
        quote_basket::<Cad, i64>(&two_b, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
    let two_meta = metadata_from_quote(&two_q.line_metadata);
    let two_order = Order::new(
        two_q.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 2_000,
        },
    )
    .unwrap();
    let two_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 730_002,
                order_number: None,
                order: &two_order,
                line_metadata: &two_meta,
                channel: "pos",
                stock_lines: &[
                    StockLine {
                        line_id: 1,
                        stock: Quantity::from_thousandths(1_000, key_a),
                    },
                    StockLine {
                        line_id: 2,
                        stock: Quantity::from_thousandths(1_000, key_b),
                    },
                ],
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[ShortfallOverride {
                    line_id: 1,
                    reason: "Found one".into(),
                }],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 1_000,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 900_102,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_000,
                },
                request_key: "sale-730002-two-shortfall",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(two_err, Err(Error::Invalid)));

    // 3. Critical #1 + Important #8: mixed cash (priority 10, payment_id 200) +
    //    gift_card (priority 30, payment_id 100) return + exact replay.
    let (mix_order, mix_meta) = make_catalog_order(variant_a, 1_000, t0 + 3_000);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 730_003,
                order_number: None,
                order: &mix_order,
                line_metadata: &mix_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[
                    TenderSplitEntry {
                        tender_code: "gift_card".into(),
                        amount_minor: 400,
                        external_ref: None,
                        gift_card_digest: Some(gc_a),
                        payment_id: 100,
                    },
                    TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 600,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 200,
                    },
                ],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_000,
                },
                request_key: "sale-730003-mix",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();

    let mix_ret = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 730_003,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[900_201, 900_202],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_500,
                },
                request_key: "ret-730003-mix",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                3,
                730_003,
                1,
                1_000,
                ReturnDisposition::Restock,
                1_000,
                vec![
                    (200, "cash".into(), 600, 600),
                    (100, "gift_card".into(), 400, 0),
                ],
                7,
            ),
            |_line_id, _unit| key_a,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(mix_ret.stock_state, None);
    assert!(!mix_ret.replayed);

    let mix_ret_replay = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 730_003,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[900_201, 900_202],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_500,
                },
                request_key: "ret-730003-mix",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                3,
                730_003,
                1,
                1_000,
                ReturnDisposition::Restock,
                1_000,
                vec![
                    (200, "cash".into(), 600, 600),
                    (100, "gift_card".into(), 400, 0),
                ],
                7,
            ),
            |_line_id, _unit| key_a,
        )
        .await
    })
    .await
    .unwrap();
    assert!(mix_ret_replay.replayed);
    assert_eq!(mix_ret_replay.stock_state, None);
    let pairs: Vec<(String, String)> = sqlx::query_as(
        "SELECT payment_id::text, parent_payment_id::text FROM baskrel_pos.sale_tenders
         WHERE store_id = $1 AND order_id = 730003 AND direction = 'refund' ORDER BY payment_id",
    )
    .bind(store as i64)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(
        pairs,
        vec![
            ("900201".into(), "200".into()),
            ("900202".into(), "100".into()),
        ]
    );

    // 4. Critical #3: multi-gift-card return refunds in ascending digest order BEFORE payment events.
    let (mgc_order, mgc_meta) = make_catalog_order(variant_a, 600, t0 + 4_000);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 730_004,
                order_number: None,
                order: &mgc_order,
                line_metadata: &mgc_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[
                    TenderSplitEntry {
                        tender_code: "gift_card".into(),
                        amount_minor: 300,
                        external_ref: None,
                        gift_card_digest: Some(gc_c),
                        payment_id: 900_301,
                    },
                    TenderSplitEntry {
                        tender_code: "gift_card".into(),
                        amount_minor: 300,
                        external_ref: None,
                        gift_card_digest: Some(gc_b),
                        payment_id: 900_302,
                    },
                ],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 4_000,
                },
                request_key: "sale-730004-mgc",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    gift_cards.observed_refunds.lock().unwrap().clear();
    transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 730_004,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Discard,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[900_311, 900_312],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 4_500,
                },
                request_key: "ret-730004-mgc",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                3,
                730_004,
                1,
                1_000,
                ReturnDisposition::Discard,
                600,
                vec![
                    (900_301, "gift_card".into(), 300, 0),
                    (900_302, "gift_card".into(), 300, 0),
                ],
                7,
            ),
            |_line_id, _unit| key_a,
        )
        .await
    })
    .await
    .unwrap();
    let seen_refunds = gift_cards.observed_refunds.lock().unwrap().clone();
    assert_eq!(seen_refunds, vec![(gc_b, 0), (gc_c, 0)]);

    // 5. Critical #3 + Important #5: partial with held gift card rejects new gift card on leg 2;
    //    commit_sale replay mismatch returns Conflict; complete_partial_sale replay works after return.
    let rule_55 = Rule::new(55, Cad, Benefit::Percent(1_000));
    coupons.register_rule(store, &rule_55, 1, true);
    let ctx_55 = Context {
        now: (t0 + 5_000).div_euclid(1_000),
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(1_000, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let mut b_part_730 = CounterBasket::new(730, store, register_id).unwrap();
    b_part_730
        .add_line(catalog_line(1, variant_a as u64, 1_000, 1))
        .unwrap();
    b_part_730.set_coupon(55).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b_part_730, None).await)
        .await
        .unwrap();
    let q_part_730 = quote_basket::<Cad, i64>(
        &b_part_730,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&rule_55, &ctx_55)),
    )
    .unwrap();
    let part_meta = metadata_from_quote(&q_part_730.line_metadata);
    let part_order = Order::new(
        q_part_730.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 5_000,
        },
    )
    .unwrap();
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(730),
                expected_basket_revision: Some(b_part_730.revision()),
                order_id: 730_005,
                order_number: None,
                order: &part_order,
                line_metadata: &part_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 55,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_55, &ctx_55)),
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "gift_card".into(),
                    amount_minor: 300,
                    external_ref: None,
                    gift_card_digest: Some(gc_a),
                    payment_id: 900_401,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 5_000,
                },
                request_key: "sale-730005-part",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();

    // Replay mismatch: omitted held gift card -> Conflict.
    let replay_no_gc = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(730),
                expected_basket_revision: Some(b_part_730.revision()),
                order_id: 730_005,
                order_number: None,
                order: &part_order,
                line_metadata: &part_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 55,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_55, &ctx_55)),
                tier_purchase: None,
                entries: &[],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 5_000,
                },
                request_key: "sale-730005-part",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(replay_no_gc, Err(Error::Conflict)));

    // Replay mismatch: different coupon -> Conflict.
    let replay_bad_coupon = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(730),
                expected_basket_revision: Some(b_part_730.revision()),
                order_id: 730_005,
                order_number: None,
                order: &part_order,
                line_metadata: &part_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 999,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_55, &ctx_55)),
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "gift_card".into(),
                    amount_minor: 300,
                    external_ref: None,
                    gift_card_digest: Some(gc_a),
                    payment_id: 900_401,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 5_000,
                },
                request_key: "sale-730005-part",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(replay_bad_coupon, Err(Error::Conflict)));

    // Leg 2 rejects adding a new gift card when leg 1 already holds one.
    let leg2_new_gc = transaction(&mut db, async |tx| {
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: s1.id(),
                order_id: 730_005,
                currency: Cad,
                expected_order_revision: 0,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "gift_card".into(),
                    amount_minor: 600,
                    external_ref: None,
                    gift_card_digest: Some(gc_b),
                    payment_id: 900_402,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 5_500,
                },
                request_key: "sale-730005-leg2-gc",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await;
    assert!(matches!(leg2_new_gc, Err(Error::Invalid)));

    // Complete leg 2 with card, return the item (lowering order.totals().gross to 0),
    // then replay complete_partial_sale -> must still succeed using sale.order_gross_minor!
    transaction(&mut db, async |tx| {
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: s1.id(),
                order_id: 730_005,
                currency: Cad,
                expected_order_revision: 0,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "card".into(),
                    amount_minor: 600,
                    external_ref: Some("T-700".into()),
                    gift_card_digest: None,
                    payment_id: 900_403,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 5_600,
                },
                request_key: "sale-730005-leg2-card",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await
    .unwrap();
    transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 730_005,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Discard,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[900_411, 900_412],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 5_700,
                },
                request_key: "ret-730005",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                3,
                730_005,
                1,
                1_000,
                ReturnDisposition::Discard,
                900,
                vec![
                    (900_403, "card".into(), 600, 0),
                    (900_401, "gift_card".into(), 300, 0),
                ],
                7,
            ),
            |_line_id, _unit| key_a,
        )
        .await
    })
    .await
    .unwrap();
    let leg2_replay = transaction(&mut db, async |tx| {
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: s1.id(),
                order_id: 730_005,
                currency: Cad,
                expected_order_revision: 0,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "card".into(),
                    amount_minor: 600,
                    external_ref: Some("T-700".into()),
                    gift_card_digest: None,
                    payment_id: 900_403,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 5_600,
                },
                request_key: "sale-730005-leg2-card",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await
    .unwrap();
    assert!(leg2_replay.replayed);

    // Mismatched session_id on complete_partial_sale replay -> Conflict.
    let leg2_wrong_session = transaction(&mut db, async |tx| {
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: 999_999,
                order_id: 730_005,
                currency: Cad,
                expected_order_revision: 0,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "card".into(),
                    amount_minor: 600,
                    external_ref: Some("T-700".into()),
                    gift_card_digest: None,
                    payment_id: 900_403,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 5_600,
                },
                request_key: "sale-730005-leg2-card",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await;
    assert!(matches!(leg2_wrong_session, Err(Error::Conflict)));

    // 6. I8: close_session rejects counted_cash_minor: Some(_) without opening_float_minor before closing.
    //    And on a clean session, two distinct reports ("z-close" and "z-audit") coexist cleanly!
    let s1_now = transaction(&mut db, async |tx| load_session(tx, store, 501).await)
        .await
        .unwrap();
    let bad_close = transaction(&mut db, async |tx| {
        close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id: 501,
                expected_revision: s1_now.revision(),
                actor: 7,
                at_ms: t0 + 10_000,
                closed_local_day: "2026-03-12",
                counted_cash_minor: Some(500),
                closing_note: None,
            },
        )
        .await
    })
    .await;
    assert!(matches!(
        bad_close,
        Err(Error::Pos(baskrel_pos::Error::Invalid))
    ));
    transaction(&mut db, async |tx| {
        close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id: 501,
                expected_revision: s1_now.revision(),
                actor: 7,
                at_ms: t0 + 10_000,
                closed_local_day: "2026-03-12",
                counted_cash_minor: None,
                closing_note: None,
            },
        )
        .await
    })
    .await
    .unwrap();

    // Open session 502 with float, record 2¢ rounded-to-0 sale, close, archive BOTH reports.
    let s2 = transaction(&mut db, async |tx| {
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 502,
                config: &cfg,
                actor: 7,
                at_ms: t0 + 20_000,
                local_day: "2026-03-13",
                opening_float_minor: Some(1_000),
                request_key: "s502-open",
            },
        )
        .await
    })
    .await
    .unwrap();
    let (tiny2_order, tiny2_meta) = make_catalog_order(variant_a, 2, t0 + 21_000);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s2.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 730_006,
                order_number: None,
                order: &tiny2_order,
                line_metadata: &tiny2_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 0,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 900_501,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::NearestIncrement { increment_minor: 5 },
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 21_000,
                },
                request_key: "sale-730006-tiny2",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    let s2_now = transaction(&mut db, async |tx| load_session(tx, store, 502).await)
        .await
        .unwrap();
    let (arch_main, arch_audit) = transaction(&mut db, async |tx| {
        close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id: 502,
                expected_revision: s2_now.revision(),
                actor: 7,
                at_ms: t0 + 25_000,
                closed_local_day: "2026-03-13",
                counted_cash_minor: Some(1_000),
                closing_note: None,
            },
        )
        .await?;
        let a1 = prepare_and_archive(
            tx,
            store,
            register_id,
            502,
            "z-close",
            7,
            t0 + 26_000,
            b"MAIN".to_vec(),
        )
        .await?;
        let a2 = prepare_and_archive(
            tx,
            store,
            register_id,
            502,
            "z-audit",
            7,
            t0 + 26_000,
            b"AUDIT".to_vec(),
        )
        .await?;
        Ok::<_, Error>((a1, a2))
    })
    .await
    .unwrap();
    assert_eq!(arch_main.summary.gross_sales_minor, 2);
    assert_eq!(arch_main.summary.cash_rounding_delta_minor, -2);
    assert_eq!(arch_audit.summary.gross_sales_minor, 2);

    let daily = DailyCompletionSummary {
        store,
        currency: "CAD".into(),
        day: "2026-03-13".into(),
        start_ms: t0 + 20_000,
        end_ms: t0 + 25_000,
        gross_completed_minor: 2,
        refunds_minor: 0,
        tenders: vec![TenderBucketTotal {
            tender_code: "cash".into(),
            captures_minor: 2,
            refunds_minor: 0,
            net_minor: 2,
        }],
    };
    let recon_main = transaction(&mut db, async |tx| {
        build_reconciliation(tx, store, "z-close", "2026-03-13", &daily).await
    })
    .await
    .unwrap();
    let recon_audit = transaction(&mut db, async |tx| {
        build_reconciliation(tx, store, "z-audit", "2026-03-13", &daily).await
    })
    .await
    .unwrap();
    assert_eq!(recon_main.status, ReconciliationStatus::Balanced);
    assert_eq!(recon_main.session_count, 1);
    assert_eq!(recon_audit.status, ReconciliationStatus::Balanced);
    assert_eq!(recon_audit.session_count, 1);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn final_fix_wave_settlement_replay_basket_stock_and_authority() {
    let mut db = connect_all().await;
    let store = 1006;
    let register_id = 1;
    let location = 1;
    let variant = 50_006_i64;
    let key = StockKey { location, variant };
    let cfg = register_cfg(store, register_id);
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let gc_a = digest(0x61);
    FakeGiftCards::seed(&mut db, 61, store, gc_a, 2_000).await;

    let t0 = 1_773_400_000_000_i64;
    let stock_exp = db_now_ms(&mut db).await + 900_000;
    let s1 = transaction(&mut db, async |tx| {
        stock::load_opening(tx, &[Quantity::from_thousandths(20_000, key)])
            .await
            .unwrap();
        register_device(tx, &cfg).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 601,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-03-14",
                opening_float_minor: Some(5_000),
                request_key: "s601-open",
            },
        )
        .await
    })
    .await
    .unwrap();

    let make_cat = |price: i64, qty: u32, at_ms: i64| {
        let mut b = CounterBasket::new(1, store, register_id).unwrap();
        b.add_line(catalog_line(1, variant as u64, price, qty))
            .unwrap();
        let q = quote_basket::<Cad, i64>(&b, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
        let meta = metadata_from_quote(&q.line_metadata);
        (
            Order::new(q.cart_quote, Stamp { actor: 7, at_ms }).unwrap(),
            meta,
        )
    };

    // C1: changed tender (cash -> card) and changed tendered_minor (1000 -> 2000) fail replay with Conflict.
    let (ord_c1, meta_c1) = make_cat(1_000, 1, t0 + 1_000);
    let sl_1 = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, key),
    }];
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 830_001,
                order_number: None,
                order: &ord_c1,
                line_metadata: &meta_c1,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 1_000,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 830_101,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_000,
                },
                request_key: "sale-830001",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();

    for (code, amt) in [("card", 1_000_i64), ("cash", 2_000_i64)] {
        let err = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id: s1.id(),
                    basket_id: None,
                    expected_basket_revision: None,
                    order_id: 830_001,
                    order_number: None,
                    order: &ord_c1,
                    line_metadata: &meta_c1,
                    channel: "pos",
                    stock_lines: &sl_1,
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: None,
                    entries: &[TenderSplitEntry {
                        tender_code: code.into(),
                        amount_minor: amt,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 830_101,
                    }],
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: t0 + 1_000,
                    },
                    request_key: "sale-830001",
                },
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await
        })
        .await;
        assert!(matches!(err, Err(Error::Conflict)));
    }

    // I1 + C1 leg-2: 500 card leg 1, then 505 cash leg 2 on 1003 gross; leg-1 replay still succeeds!
    let (ord_i1, meta_i1) = make_cat(1_003, 1, t0 + 2_000);
    let nickel = CashRoundingPolicy::NearestIncrement { increment_minor: 5 };
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 830_002,
                order_number: None,
                order: &ord_i1,
                line_metadata: &meta_i1,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "card".into(),
                    amount_minor: 500,
                    external_ref: Some("1234567-0_1".into()),
                    gift_card_digest: None,
                    payment_id: 830_201,
                }],
                catalog: &catalog,
                rounding: nickel,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_000,
                },
                request_key: "sale-830002-l1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    let l2 = transaction(&mut db, async |tx| {
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: s1.id(),
                order_id: 830_002,
                currency: Cad,
                expected_order_revision: 1,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 505,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 830_202,
                }],
                catalog: &catalog,
                rounding: nickel,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_100,
                },
                request_key: "sale-830002-l2",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(l2.stock_replayed, Some(false));
    let l1_replay = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 830_002,
                order_number: None,
                order: &ord_i1,
                line_metadata: &meta_i1,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "card".into(),
                    amount_minor: 500,
                    external_ref: Some("1234567-0_1".into()),
                    gift_card_digest: None,
                    payment_id: 830_201,
                }],
                catalog: &catalog,
                rounding: nickel,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_000,
                },
                request_key: "sale-830002-l1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(l1_replay.replayed);
    assert_eq!(l1_replay.settlement.unwrap().cash_rounding_delta_minor, 0);

    // Leg-2 gift card cannot be replayed as cash.
    let (ord_gc2, meta_gc2) = make_cat(1_000, 1, t0 + 2_500);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 830_003,
                order_number: None,
                order: &ord_gc2,
                line_metadata: &meta_gc2,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 500,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 830_301,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_500,
                },
                request_key: "sale-830003-l1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    transaction(&mut db, async |tx| {
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: s1.id(),
                order_id: 830_003,
                currency: Cad,
                expected_order_revision: 1,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "gift_card".into(),
                    amount_minor: 500,
                    external_ref: None,
                    gift_card_digest: Some(gc_a),
                    payment_id: 830_302,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_600,
                },
                request_key: "sale-830003-l2",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await
    .unwrap();
    let leg2_gc_as_cash = transaction(&mut db, async |tx| {
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: s1.id(),
                order_id: 830_003,
                currency: Cad,
                expected_order_revision: 1,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 500,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 830_302,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_600,
                },
                request_key: "sale-830003-l2",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await;
    assert!(matches!(leg2_gc_as_cash, Err(Error::Conflict)));

    // C2: stale basket revision, discounted order with coupon: None, wrong manual override target permit.
    let mut b2 = CounterBasket::new(601, store, register_id).unwrap();
    b2.add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    b2.set_customer(Some(88), Some(vec!["vip".into()])).unwrap();
    b2.set_manual_override(ManualDiscountOverride {
        target: DiscountTarget::Line { line_id: 1 },
        amount_minor: 200,
        reason: "VIP".into(),
        authorized_by: 7,
        at_ms: t0 + 3_000,
    })
    .unwrap();
    let q_ov =
        quote_basket::<Cad, i64>(&b2, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None).unwrap();
    let meta_ov = metadata_from_quote(&q_ov.line_metadata);
    let ord_ov = Order::new(
        q_ov.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 3_000,
        },
    )
    .unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b2, None).await)
        .await
        .unwrap();
    // Stale expected_basket_revision rejected.
    let stale_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(601),
                expected_basket_revision: Some(9),
                order_id: 830_004,
                order_number: None,
                order: &ord_ov,
                line_metadata: &meta_ov,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 800,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 830_401,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_000,
                },
                request_key: "sale-830004",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(stale_err, Err(Error::Stale)));
    // Basket-less discounted order with coupon: None and no override permit rejected.
    let no_coupon_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 830_004,
                order_number: None,
                order: &ord_ov,
                line_metadata: &meta_ov,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 800,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 830_401,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_000,
                },
                request_key: "sale-830004",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(
        no_coupon_err,
        Err(Error::Pos(baskrel_pos::Error::Unauthorized))
    ));
    // C4: wrong override target (Cart instead of Line { 1 }) rejected.
    let wrong_target_permit = mint_permit(
        store,
        7,
        PosCommand {
            permission: PosPermission::ManualDiscountOverride,
            store,
            register_id,
            session_id: s1.id(),
            expected_revision: b2.revision(),
            order_id: Some(830_004),
            amount_minor: Some(200),
            effect: Some(PosCommandEffect::ManualOverride {
                target: DiscountTarget::Cart,
                amount_minor: 200,
                currency: *b"CAD",
            }),
        },
    );
    let wrong_ov_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(601),
                expected_basket_revision: Some(b2.revision()),
                order_id: 830_004,
                order_number: None,
                order: &ord_ov,
                line_metadata: &meta_ov,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 800,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 830_401,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_000,
                },
                request_key: "sale-830004",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            Some(wrong_target_permit),
        )
        .await
    })
    .await;
    assert!(matches!(
        wrong_ov_err,
        Err(Error::Pos(baskrel_pos::Error::Unauthorized))
    ));

    // C3: empty or under-covered stock_lines on 2-unit catalog order rejected.
    let (ord_c3, meta_c3) = make_cat(500, 2, t0 + 4_000);
    for bad_sl in [
        &[][..],
        &[StockLine {
            line_id: 1,
            stock: Quantity::from_thousandths(1_000, key),
        }][..],
    ] {
        let err = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id: s1.id(),
                    basket_id: None,
                    expected_basket_revision: None,
                    order_id: 830_005,
                    order_number: None,
                    order: &ord_c3,
                    line_metadata: &meta_c3,
                    channel: "pos",
                    stock_lines: bad_sl,
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: None,
                    entries: &[TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 1_000,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 830_501,
                    }],
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: t0 + 4_000,
                    },
                    request_key: "sale-830005",
                },
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await
        })
        .await;
        assert!(matches!(err, Err(Error::Invalid)));
    }

    // I7: PAN external_ref and cash external_ref rejected inside commit_sale.
    for (code, ext) in [("cash", "TERM-1"), ("card", "4532-1234-5678-9012")] {
        let err = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id: s1.id(),
                    basket_id: None,
                    expected_basket_revision: None,
                    order_id: 830_006,
                    order_number: None,
                    order: &ord_c1,
                    line_metadata: &meta_c1,
                    channel: "pos",
                    stock_lines: &sl_1,
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: None,
                    entries: &[TenderSplitEntry {
                        tender_code: code.into(),
                        amount_minor: 1_000,
                        external_ref: Some(ext.into()),
                        gift_card_digest: None,
                        payment_id: 830_601,
                    }],
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: t0 + 4_500,
                    },
                    request_key: "sale-830006",
                },
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await
        })
        .await;
        assert!(matches!(
            err,
            Err(Error::Pos(baskrel_pos::Error::InvalidTender))
        ));
    }

    // I11: unexpected out-of-band inventory capture before complete_partial_sale fails with Conflict.
    let (ord_i11, meta_i11) = make_cat(1_000, 1, t0 + 5_000);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 830_007,
                order_number: None,
                order: &ord_i11,
                line_metadata: &meta_i11,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 400,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 830_701,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 5_000,
                },
                request_key: "sale-830007-l1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        stock::transition(tx, "sale-830007-l1", baskrel_inventory::Action::Capture)
            .await
            .unwrap();
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let unexpected_cap = transaction(&mut db, async |tx| {
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: s1.id(),
                order_id: 830_007,
                currency: Cad,
                expected_order_revision: 1,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 600,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 830_702,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 5_100,
                },
                request_key: "sale-830007-l2",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await;
    assert!(matches!(unexpected_cap, Err(Error::Conflict)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn final_fix_wave_refund_rounding_receipts_custom_zero_and_reclass() {
    let mut db = connect_all().await;
    let store = 1007;
    let register_id = 1;
    let location = 1;
    let variant = 50_007_i64;
    let key = StockKey { location, variant };
    let cfg = register_cfg(store, register_id);
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let nickel = CashRoundingPolicy::NearestIncrement { increment_minor: 5 };
    let t0 = 1_773_500_000_000_i64;
    let stock_exp = db_now_ms(&mut db).await + 900_000;

    let s1 = transaction(&mut db, async |tx| {
        stock::load_opening(tx, &[Quantity::from_thousandths(20_000, key)])
            .await
            .unwrap();
        register_device(tx, &cfg).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 701,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-03-15",
                opening_float_minor: Some(5_000),
                request_key: "s701-open",
            },
        )
        .await
    })
    .await
    .unwrap();
    let sl_1 = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, key),
    }];

    // C5: 2¢ -> 0¢, 502¢ -> 500¢, 503¢ -> 505¢ full cash refunds unwind exact collected cash.
    for (idx, (gross, tendered, expected_phys, expected_delta)) in [
        (2_i64, 0_i64, 0_i64, -2_i64),
        (502, 500, 500, -2),
        (503, 505, 505, 2),
    ]
    .into_iter()
    .enumerate()
    {
        let oid = 840_001 + idx as i64;
        let pay_id = 840_101 + idx as u64;
        let ref_id = 840_201 + idx as u64;
        let mut b = CounterBasket::new(1, store, register_id).unwrap();
        b.add_line(catalog_line(1, variant as u64, gross, 1))
            .unwrap();
        let q = quote_basket::<Cad, i64>(&b, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
        let meta = metadata_from_quote(&q.line_metadata);
        let ord = Order::new(
            q.cart_quote,
            Stamp {
                actor: 7,
                at_ms: t0 + 1_000 + idx as i64 * 100,
            },
        )
        .unwrap();
        let req_key = format!("sale-{oid}");
        let ret_key = format!("ret-{oid}");
        transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id: s1.id(),
                    basket_id: None,
                    expected_basket_revision: None,
                    order_id: oid,
                    order_number: None,
                    order: &ord,
                    line_metadata: &meta,
                    channel: "pos",
                    stock_lines: &sl_1,
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: None,
                    entries: &[TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: tendered,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: pay_id,
                    }],
                    catalog: &catalog,
                    rounding: nickel,
                    base_command_id: 1,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: t0 + 1_000 + idx as i64 * 100,
                    },
                    request_key: &req_key,
                },
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await?;
            return_pos_line(
                tx,
                &PosReturnRequest {
                    store,
                    session_id: s1.id(),
                    order_id: oid,
                    currency: Cad,
                    line_id: 1,
                    quantity: Quantity::from_thousandths(1_000, 1_i64),
                    disposition: ReturnDisposition::Restock,
                    expected_order_revision: 2,
                    expected_stock_revision: 0,
                    catalog: &catalog,
                    refund_payment_ids: &[ref_id],
                    variance_ids: &[],
                    variance_reason: None,
                    base_command_id: 10,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: t0 + 1_050 + idx as i64 * 100,
                    },
                    request_key: &ret_key,
                },
                &gift_cards,
                return_permit(
                    store,
                    register_id,
                    s1.id(),
                    2,
                    oid as u64,
                    1,
                    1_000,
                    ReturnDisposition::Restock,
                    gross,
                    vec![(pay_id, "cash".into(), gross, expected_phys)],
                    7,
                ),
                |_l, _u| key,
            )
            .await
        })
        .await
        .unwrap();

        let ref_row: (i64, i64, i64) = sqlx::query_as(
            "SELECT tendered_minor, applied_minor, rounding_delta_minor
             FROM baskrel_pos.sale_tenders WHERE store_id = $1 AND payment_id = $2::text::numeric",
        )
        .bind(store as i64)
        .bind(ref_id.to_string())
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(ref_row, (expected_phys, gross, expected_delta));
    }
    let after_round_ret = transaction(&mut db, async |tx| load_session(tx, store, 701).await)
        .await
        .unwrap();
    assert_eq!(
        after_round_ret.cash_sales_minor(),
        after_round_ret.cash_refunds_minor()
    );

    // C9: replay return with wrong request_key and empty refund_payment_ids fails with Conflict.
    let wrong_ret_key = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 840_002,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 2,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_150,
                },
                request_key: "ret-wrong-key",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                2,
                840_002,
                1,
                1_000,
                ReturnDisposition::Restock,
                502,
                vec![(840_102, "cash".into(), 502, 500)],
                7,
            ),
            |_l, _u| key,
        )
        .await
    })
    .await;
    assert!(matches!(wrong_ret_key, Err(Error::Conflict)));

    // I2: returnable Kind::Custom line returns via order-only path; 100%-discounted zero-value return succeeds.
    let mut b_cust = CounterBasket::new(1, store, register_id).unwrap();
    b_cust.add_line(custom_line(1, 500, 1)).unwrap();
    let q_cust =
        quote_basket::<Cad, i64>(&b_cust, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
    let meta_cust = metadata_from_quote(&q_cust.line_metadata);
    let ord_cust = Order::new(
        q_cust.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 2_000,
        },
    )
    .unwrap();
    let cust_ret = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 840_010,
                order_number: None,
                order: &ord_cust,
                line_metadata: &meta_cust,
                channel: "pos",
                stock_lines: &[],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 500,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 840_301,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_000,
                },
                request_key: "sale-840010-cust",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 840_010,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 2,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[840_302],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_100,
                },
                request_key: "ret-840010-cust",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                2,
                840_010,
                1,
                1_000,
                ReturnDisposition::Restock,
                500,
                vec![(840_301, "cash".into(), 500, 500)],
                7,
            ),
            |_l, _u| key,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(cust_ret.stock_replayed, None);

    let mut b_zero = CounterBasket::new(702, store, register_id).unwrap();
    b_zero
        .add_line(catalog_line(1, variant as u64, 500, 1))
        .unwrap();
    b_zero
        .set_manual_override(ManualDiscountOverride {
            target: DiscountTarget::Line { line_id: 1 },
            amount_minor: 500,
            reason: "100% comp".into(),
            authorized_by: 7,
            at_ms: t0 + 2_200,
        })
        .unwrap();
    let q_zero =
        quote_basket::<Cad, i64>(&b_zero, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
    let meta_zero = metadata_from_quote(&q_zero.line_metadata);
    let ord_zero = Order::new(
        q_zero.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 2_200,
        },
    )
    .unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b_zero, None).await)
        .await
        .unwrap();
    let zero_ret = transaction(&mut db, async |tx| {
        let ov_permit = mint_permit(
            store,
            7,
            PosCommand {
                permission: PosPermission::ManualDiscountOverride,
                store,
                register_id,
                session_id: s1.id(),
                expected_revision: b_zero.revision(),
                order_id: Some(840_011),
                amount_minor: Some(500),
                effect: Some(PosCommandEffect::ManualOverride {
                    target: DiscountTarget::Line { line_id: 1 },
                    amount_minor: 500,
                    currency: *b"CAD",
                }),
            },
        );
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(702),
                expected_basket_revision: Some(b_zero.revision()),
                order_id: 840_011,
                order_number: None,
                order: &ord_zero,
                line_metadata: &meta_zero,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_200,
                },
                request_key: "sale-840011-zero",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            Some(ov_permit),
        )
        .await?;
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 840_011,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 1,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_300,
                },
                request_key: "ret-840011-zero",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                1,
                840_011,
                1,
                1_000,
                ReturnDisposition::Restock,
                0,
                vec![],
                7,
            ),
            |_l, _u| key,
        )
        .await
    })
    .await
    .unwrap();
    assert!(!zero_ret.replayed);

    // I3: pre-existing unpaid Balance::Refund credit blocks fresh POS return instead of being swept in.
    let mut b_two = CounterBasket::new(1, store, register_id).unwrap();
    b_two
        .add_line(catalog_line(1, variant as u64, 500, 1))
        .unwrap();
    b_two
        .add_line(catalog_line(2, variant as u64, 500, 1))
        .unwrap();
    let q_two =
        quote_basket::<Cad, i64>(&b_two, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
    let meta_two = metadata_from_quote(&q_two.line_metadata);
    let ord_two = Order::new(
        q_two.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 3_000,
        },
    )
    .unwrap();
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 840_012,
                order_number: None,
                order: &ord_two,
                line_metadata: &meta_two,
                channel: "pos",
                stock_lines: &[
                    StockLine {
                        line_id: 1,
                        stock: Quantity::from_thousandths(1_000, key),
                    },
                    StockLine {
                        line_id: 2,
                        stock: Quantity::from_thousandths(1_000, key),
                    },
                ],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 1_000,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 840_401,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_000,
                },
                request_key: "sale-840012-i3",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        orders::apply(
            tx,
            840_012,
            Cad,
            orders::Command {
                id: 50,
                expected: 2,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_050,
                },
                action: baskrel_orders::Action::Return {
                    line_id: 1,
                    quantity: Quantity::from_thousandths(1_000, 1_i64),
                },
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let sweep_err = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 840_012,
                currency: Cad,
                line_id: 2,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[840_402],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 60,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_100,
                },
                request_key: "ret-840012-sweep",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                3,
                840_012,
                2,
                1_000,
                ReturnDisposition::Restock,
                500,
                vec![(840_401, "cash".into(), 500, 500)],
                7,
            ),
            |_l, _u| key,
        )
        .await
    })
    .await;
    assert!(matches!(sweep_err, Err(Error::Conflict)));

    // I5: open_partial reclassification rejected; historical gift_card code remapped to ManualOther rejected.
    let mut b_part = CounterBasket::new(1, store, register_id).unwrap();
    b_part
        .add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    let q_part =
        quote_basket::<Cad, i64>(&b_part, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
    let meta_part = metadata_from_quote(&q_part.line_metadata);
    let ord_part = Order::new(
        q_part.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 4_000,
        },
    )
    .unwrap();
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 840_013,
                order_number: None,
                order: &ord_part,
                line_metadata: &meta_part,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 500,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 840_501,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 4_000,
                },
                request_key: "sale-840013-part",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    let open_reclass_err = transaction(&mut db, async |tx| {
        reclassify_tender(
            tx,
            &ReclassifyRequest {
                store,
                order_id: 840_013,
                reclassification: &TenderReclassification {
                    id: 101,
                    payment_id: 840_501,
                    from_tender_code: "cash".into(),
                    to_tender_code: "card".into(),
                    amount_minor: 500,
                    reason: "Try open".into(),
                    actor: 7,
                    at_ms: t0 + 4_100,
                },
                catalog: &catalog,
                request_key: "reclass-open",
            },
            reclassify_permit(
                store,
                register_id,
                s1.id(),
                1,
                840_013,
                840_501,
                "cash",
                "card",
                500,
                7,
            ),
        )
        .await
    })
    .await;
    assert!(matches!(
        open_reclass_err,
        Err(Error::Pos(baskrel_pos::Error::InvalidState))
    ));

    // I4: duplicate variance_ids rejected upfront on abort_partial_sale.
    let dup_var_err = transaction(&mut db, async |tx| {
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: s1.id(),
                order_id: 840_013,
                currency: Cad,
                expected_order_revision: 1,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[CapturedRefundId {
                    capture_payment_id: 840_501,
                    refund_payment_id: 840_502,
                }],
                variance_ids: &[7, 7],
                variance_reason: Some("Dup"),
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 4_200,
                },
                request_key: "abort-840013-dup",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            Some(abort_paid_permit(
                store,
                register_id,
                s1.id(),
                1,
                840_013,
                500,
                vec![(840_501, "cash".into(), 500, 500)],
                7,
            )),
        )
        .await
    })
    .await;
    assert!(matches!(dup_var_err, Err(Error::Invalid)));

    // Remapped gift_card catalog code -> ManualOther rejected by persisted tender_kind.
    let remapped_catalog = TenderCatalog::new(vec![
        TenderSpec {
            code: "gift_card".into(),
            kind: TenderKind::ManualOther,
            label: "Remapped".into(),
            accepts_change: false,
            cash_rounding_eligible: false,
            reclassifiable: true,
            refund_priority: 10,
            enabled: true,
        },
        TenderSpec {
            code: "card".into(),
            kind: TenderKind::ExternalTerminal,
            label: "Card".into(),
            accepts_change: false,
            cash_rounding_eligible: false,
            reclassifiable: true,
            refund_priority: 20,
            enabled: true,
        },
    ])
    .unwrap();
    let gc_remap_dig = digest(0x71);
    FakeGiftCards::seed(&mut db, 71, store, gc_remap_dig, 1_000).await;
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 840_014,
                order_number: None,
                order: &ord_part,
                line_metadata: &meta_part,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "gift_card".into(),
                    amount_minor: 1_000,
                    external_ref: None,
                    gift_card_digest: Some(gc_remap_dig),
                    payment_id: 840_601,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 4_300,
                },
                request_key: "sale-840014-gc",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    let remap_err = transaction(&mut db, async |tx| {
        reclassify_tender(
            tx,
            &ReclassifyRequest {
                store,
                order_id: 840_014,
                reclassification: &TenderReclassification {
                    id: 102,
                    payment_id: 840_601,
                    from_tender_code: "gift_card".into(),
                    to_tender_code: "card".into(),
                    amount_minor: 500,
                    reason: "Sneaky".into(),
                    actor: 7,
                    at_ms: t0 + 4_400,
                },
                catalog: &remapped_catalog,
                request_key: "reclass-remap",
            },
            reclassify_permit(
                store,
                register_id,
                s1.id(),
                2,
                840_014,
                840_601,
                "gift_card",
                "card",
                500,
                7,
            ),
        )
        .await
    })
    .await;
    assert!(matches!(
        remap_err,
        Err(Error::Pos(baskrel_pos::Error::NotReclassifiable))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn final_fix_wave_z_close_cutoff_fingerprint_variances_shifts_and_evidence() {
    let mut db = connect_all().await;
    let store = 1008;
    let register_id = 1;
    let location = 1;
    let variant = 50_008_i64;
    let key = StockKey { location, variant };
    let cfg = register_cfg(store, register_id);
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let t0 = 1_773_600_000_000_i64;
    let stock_exp = db_now_ms(&mut db).await + 900_000;

    // I10: shift start replays after shift end and rejects fresh shift on closed session.
    let s1 = transaction(&mut db, async |tx| {
        stock::load_opening(tx, &[Quantity::from_thousandths(20_000, key)])
            .await
            .unwrap();
        register_device(tx, &cfg).await?;
        let s = open_session(
            tx,
            &OpenSessionRequest {
                session_id: 801,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-03-16",
                opening_float_minor: Some(5_000),
                request_key: "s801-open",
            },
        )
        .await?;
        let shift = OperatorShift {
            store,
            register_id,
            session_id: 801,
            operator_person: 7,
            started_at_ms: t0,
            ended_at_ms: None,
        };
        record_shift_start(tx, 801, &shift, "shift-801").await?;
        record_shift_end(tx, store, 801, t0 + 1_000).await?;
        let replayed = record_shift_start(tx, 801, &shift, "shift-801").await?;
        assert_eq!(replayed.ended_at_ms, Some(t0 + 1_000));
        Ok::<_, Error>(s)
    })
    .await
    .unwrap();

    // Terminal sale (800¢) + aborted partial (200¢ cash) to verify C6, C7, C8, I9, and offsetting variances.
    let mut b_term = CounterBasket::new(1, store, register_id).unwrap();
    b_term
        .add_line(catalog_line(1, variant as u64, 800, 1))
        .unwrap();
    let q_term =
        quote_basket::<Cad, i64>(&b_term, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
    let meta_term = metadata_from_quote(&q_term.line_metadata);
    let ord_term = Order::new(
        q_term.cart_quote.clone(),
        Stamp {
            actor: 7,
            at_ms: t0 + 2_000,
        },
    )
    .unwrap();
    let ord_abort = Order::new(
        q_term.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 2_100,
        },
    )
    .unwrap();
    let sl_1 = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, key),
    }];
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 850_001,
                order_number: None,
                order: &ord_term,
                line_metadata: &meta_term,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "card".into(),
                    amount_minor: 800,
                    external_ref: Some("TERM-850".into()),
                    gift_card_digest: None,
                    payment_id: 850_101,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_000,
                },
                request_key: "sale-850001",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 850_002,
                order_number: None,
                order: &ord_abort,
                line_metadata: &meta_term,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 200,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 850_201,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_100,
                },
                request_key: "sale-850002",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: s1.id(),
                order_id: 850_002,
                currency: Cad,
                expected_order_revision: 1,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[CapturedRefundId {
                    capture_payment_id: 850_201,
                    refund_payment_id: 850_202,
                }],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_200,
                },
                request_key: "abort-850002",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            Some(abort_paid_permit(
                store,
                register_id,
                s1.id(),
                1,
                850_002,
                200,
                vec![(850_201, "cash".into(), 200, 200)],
                7,
            )),
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Close session 801, verify fresh shift on closed session fails (I10).
    let s1_now = transaction(&mut db, async |tx| load_session(tx, store, 801).await)
        .await
        .unwrap();
    transaction(&mut db, async |tx| {
        close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id: 801,
                expected_revision: s1_now.revision(),
                actor: 7,
                at_ms: t0 + 5_000,
                closed_local_day: "2026-03-16",
                counted_cash_minor: Some(5_000),
                closing_note: None,
            },
        )
        .await
    })
    .await
    .unwrap();
    let closed_shift_err = transaction(&mut db, async |tx| {
        record_shift_start(
            tx,
            802,
            &OperatorShift {
                store,
                register_id,
                session_id: 801,
                operator_person: 7,
                started_at_ms: t0 + 5_100,
                ended_at_ms: None,
            },
            "shift-802",
        )
        .await
    })
    .await;
    assert!(matches!(
        closed_shift_err,
        Err(Error::Pos(baskrel_pos::Error::InvalidState))
    ));

    // C7: prepare Z-close before post-close terminal refund; C6: gross_sales_minor == 800 (aborted excluded).
    let prepared = transaction(&mut db, async |tx| {
        prepare_z_close(
            tx,
            &PrepareZCloseRequest {
                store,
                register_id,
                session_id: 801,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                document: b"DOC-V1".to_vec(),
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(prepared.summary.gross_sales_minor, 800);

    // Changed document byte fails archive_z_close against expected_fingerprint.
    let bad_doc_err = transaction(&mut db, async |tx| {
        archive_z_close(
            tx,
            &ArchiveZCloseRequest {
                store,
                register_id,
                session_id: 801,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                actor: 7,
                now_ms: t0 + 6_000,
                document: b"DOC-V2".to_vec(),
                expected_fingerprint: prepared.fingerprint,
            },
        )
        .await
    })
    .await;
    assert!(matches!(bad_doc_err, Err(Error::Report(_))));

    // C8: terminal refund BETWEEN close_session and archive_z_close writes post_close = true
    //     and creates a post_close_variance row -> stale prepared.fingerprint rejected!
    transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: 801,
                order_id: 850_001,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 2,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[850_102],
                variance_ids: &[850_901],
                variance_reason: Some("Post-close terminal refund"),
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 5_500,
                },
                request_key: "ret-850001-term",
            },
            &gift_cards,
            return_permit_with_cutoff(
                store,
                register_id,
                801,
                2,
                850_001,
                1,
                1_000,
                ReturnDisposition::Restock,
                800,
                true,
                Some("Post-close terminal refund"),
                vec![(850_101, "card".into(), 800, 0)],
                7,
            ),
            |_l, _u| key,
        )
        .await
    })
    .await
    .unwrap();
    let stale_fp_err = transaction(&mut db, async |tx| {
        archive_z_close(
            tx,
            &ArchiveZCloseRequest {
                store,
                register_id,
                session_id: 801,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                actor: 7,
                now_ms: t0 + 6_000,
                document: b"DOC-V1".to_vec(),
                expected_fingerprint: prepared.fingerprint,
            },
        )
        .await
    })
    .await;
    assert!(matches!(stale_fp_err, Err(Error::Report(_))));

    // Re-prepare & archive; confirm post_close refund excluded from Z-close card bucket (remains 800).
    let archived = transaction(&mut db, async |tx| {
        prepare_and_archive(
            tx,
            store,
            register_id,
            801,
            "z-close",
            7,
            t0 + 6_000,
            b"DOC-V1".to_vec(),
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(archived.summary.post_close_variance_minor, -800);
    assert!(archived.summary.has_post_close_variance);
    assert_eq!(
        archived
            .summary
            .tenders
            .iter()
            .find(|t| t.tender_code == "card")
            .unwrap()
            .net_minor,
        800
    );

    // Internal Critical #3: add offsetting +800 variance -> sum == 0, still Discrepancy!
    let s1_closed_rev = transaction(&mut db, async |tx| load_session(tx, store, 801).await)
        .await
        .unwrap()
        .revision();
    transaction(&mut db, async |tx| {
        record_post_close_variance(
            tx,
            &PostCloseVariance {
                id: 850_902,
                store,
                register_id,
                session_id: 801,
                order_id: Some(850_001),
                tender_code: Some("card".into()),
                delta_minor: 800,
                reason: "Offsetting adjustment".into(),
                recorded_by: 7,
                at_ms: t0 + 6_500,
            },
            *b"CAD",
            Some(850_001),
            Some("card"),
            "var-850902",
            variance_permit(
                store,
                register_id,
                801,
                s1_closed_rev,
                Some(850_001),
                Some("card"),
                800,
                7,
            ),
        )
        .await
    })
    .await
    .unwrap();

    let daily = DailyCompletionSummary {
        store,
        currency: "CAD".into(),
        day: "2026-03-16".into(),
        start_ms: t0,
        end_ms: t0 + 5_000,
        gross_completed_minor: 800,
        refunds_minor: 200,
        tenders: vec![
            TenderBucketTotal {
                tender_code: "card".into(),
                captures_minor: 800,
                refunds_minor: 0,
                net_minor: 800,
            },
            TenderBucketTotal {
                tender_code: "cash".into(),
                captures_minor: 200,
                refunds_minor: 200,
                net_minor: 0,
            },
        ],
    };
    let recon = transaction(&mut db, async |tx| {
        build_reconciliation(tx, store, "z-close", "2026-03-16", &daily).await
    })
    .await
    .unwrap();
    assert_eq!(recon.post_close_variance_minor, 0);
    assert_eq!(recon.status, ReconciliationStatus::Discrepancy);

    // I9: empty day validation rejects mismatched daily store/day; tampered summary_json caught by evidence::load.
    let mismatch_daily = DailyCompletionSummary {
        store: store + 1,
        ..daily.clone()
    };
    let empty_err = transaction(&mut db, async |tx| {
        build_reconciliation(tx, store, "z-close", "2099-01-01", &mismatch_daily).await
    })
    .await;
    assert!(matches!(empty_err, Err(Error::Invalid)));

    sqlx::query(
        "UPDATE baskrel_pos.z_close_links
         SET summary_json = jsonb_set(summary_json, '{gross_sales_minor}', '999'::jsonb)
         WHERE store_id = $1 AND session_id = 801",
    )
    .bind(store as i64)
    .execute(&mut db)
    .await
    .unwrap();
    let tamper_err = transaction(&mut db, async |tx| {
        build_reconciliation(tx, store, "z-close", "2026-03-16", &daily).await
    })
    .await;
    assert!(matches!(tamper_err, Err(Error::Conflict)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn fix_pass_2_checkout_authority_and_replay_regressions() {
    let mut db = connect_all().await;
    let store = 1009;
    let register_id = 1;
    let location = 1;
    let var_a = 59_001_i64;
    let var_b = 59_002_i64;
    let key_a = StockKey {
        location,
        variant: var_a,
    };
    let key_b = StockKey {
        location,
        variant: var_b,
    };
    let cfg = register_cfg(store, register_id);
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let t0 = 1_773_700_000_000_i64;
    let stock_exp = db_now_ms(&mut db).await + 900_000;

    let gc_1 = digest(0x91);
    let gc_2 = digest(0x92);
    FakeGiftCards::seed(&mut db, 91, store, gc_1, 1_000).await;
    FakeGiftCards::seed(&mut db, 92, store, gc_2, 1_000).await;

    let s1 = transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[
                Quantity::from_thousandths(100_000, key_a),
                Quantity::from_thousandths(20_000, key_b),
            ],
        )
        .await
        .unwrap();
        register_device(tx, &cfg).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 901,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-03-17",
                opening_float_minor: Some(5_000),
                request_key: "s901-open",
            },
        )
        .await
    })
    .await
    .unwrap();

    let make_cat_order = |variant: i64, price: i64, at_ms: i64| {
        let mut b = CounterBasket::new(1, store, register_id).unwrap();
        b.add_line(catalog_line(1, variant as u64, price, 1))
            .unwrap();
        let q = quote_basket::<Cad, i64>(&b, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
        let meta = metadata_from_quote(&q.line_metadata);
        (
            Order::new(q.cart_quote, Stamp { actor: 7, at_ms }).unwrap(),
            meta,
        )
    };

    // 1. Basket optimistic revision contract: create stores basket.revision(), dup create conflicts,
    //    stale expected_revision and non-monotonic save return Error::Stale, valid save advances.
    let mut b_opt = CounterBasket::new(901, store, register_id).unwrap();
    b_opt
        .add_line(catalog_line(1, var_a as u64, 1_000, 1))
        .unwrap();
    assert_eq!(b_opt.revision(), 1);
    let saved_rev = transaction(&mut db, async |tx| save_basket(tx, &b_opt, None).await)
        .await
        .unwrap();
    assert_eq!(saved_rev, 1);

    let dup_create = transaction(&mut db, async |tx| save_basket(tx, &b_opt, None).await).await;
    assert!(matches!(dup_create, Err(Error::Conflict)));

    let non_monotonic =
        transaction(&mut db, async |tx| save_basket(tx, &b_opt, Some(1)).await).await;
    assert!(matches!(non_monotonic, Err(Error::Stale)));

    b_opt.set_customer(Some(44), None).unwrap();
    assert_eq!(b_opt.revision(), 2);
    let stale_save = transaction(&mut db, async |tx| save_basket(tx, &b_opt, Some(0)).await).await;
    assert!(matches!(stale_save, Err(Error::Stale)));
    let next_rev = transaction(&mut db, async |tx| save_basket(tx, &b_opt, Some(1)).await)
        .await
        .unwrap();
    assert_eq!(next_rev, 2);

    // 2. C3: wrong stock variant substituted for locked basket rejected with Error::Invalid
    //    BEFORE reserving stock (zero reservation rows created).
    let (ord_var, meta_var) = make_cat_order(var_a, 1_000, t0 + 100);
    let wrong_var_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(901),
                expected_basket_revision: Some(2),
                order_id: 910_001,
                order_number: None,
                order: &ord_var,
                line_metadata: &meta_var,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_b),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 1_000,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 910_101,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 100,
                },
                request_key: "sale-910001-wrong-var",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(wrong_var_err, Err(Error::Invalid)));
    let res_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_inventory.reservations WHERE request_key = 'sale-910001-wrong-var'",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(res_rows, 0);

    // 3. C2/C4: coupon provenance checks (missing quote, Applied::Fixed with coupon,
    //    manual PerLine override disguised as coupon, mismatched quote reduction).
    let rule_c = Rule::new(901, Cad, Benefit::Percent(1_000));
    coupons.register_rule(store, &rule_c, 1, true);
    let ctx_c = Context {
        now: (t0 + 200).div_euclid(1_000),
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(1_000, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let mut b_fixed = CounterBasket::new(902, store, register_id).unwrap();
    b_fixed
        .add_line(catalog_line(1, var_a as u64, 1_000, 1))
        .unwrap();
    b_fixed
        .set_manual_override(ManualDiscountOverride {
            target: DiscountTarget::Cart,
            amount_minor: 100,
            reason: "Fake fixed".into(),
            authorized_by: 7,
            at_ms: t0 + 200,
        })
        .unwrap();
    let q_fixed = quote_basket::<Cad, i64>(
        &b_fixed,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        None,
    )
    .unwrap();
    let meta_fixed = metadata_from_quote(&q_fixed.line_metadata);
    let ord_fixed = Order::new(
        q_fixed.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 200,
        },
    )
    .unwrap();
    // Basketless Applied::Fixed + Some(coupon) rejected.
    let fixed_with_coupon = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 910_002,
                order_number: None,
                order: &ord_fixed,
                line_metadata: &meta_fixed,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 901,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_c, &ctx_c)),
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 900,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 910_102,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 200,
                },
                request_key: "sale-910002-fixed-coupon",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(fixed_with_coupon, Err(Error::Conflict)));

    // Basket carrying coupon_id = 901 rejects manual line override (mismatched settled amount),
    // whole-minor settled: None bypass, and missing quote.
    let mut b_coup = CounterBasket::new(903, store, register_id).unwrap();
    b_coup
        .add_line(catalog_line(1, var_a as u64, 1_000, 1))
        .unwrap();
    b_coup.set_coupon(901).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b_coup, None).await)
        .await
        .unwrap();
    let mut b_line_ov = CounterBasket::new(904, store, register_id).unwrap();
    b_line_ov
        .add_line(catalog_line(1, var_a as u64, 1_000, 1))
        .unwrap();
    b_line_ov
        .set_manual_override(ManualDiscountOverride {
            target: DiscountTarget::Line { line_id: 1 },
            amount_minor: 150,
            reason: "Manual line".into(),
            authorized_by: 7,
            at_ms: t0 + 210,
        })
        .unwrap();
    let q_line_ov = quote_basket::<Cad, i64>(
        &b_line_ov,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        None,
    )
    .unwrap();
    let ord_line_ov = Order::new(
        q_line_ov.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 210,
        },
    )
    .unwrap();
    let line_ov_as_coupon = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(903),
                expected_basket_revision: Some(b_coup.revision()),
                order_id: 910_003,
                order_number: None,
                order: &ord_line_ov,
                line_metadata: &meta_fixed,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 901,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_c, &ctx_c)),
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 850,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 910_103,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 210,
                },
                request_key: "sale-910003-manual-as-coupon",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(line_ov_as_coupon, Err(Error::Conflict)));

    // Whole-minor coupon quote attempting settled: None bypass is rejected with Error::Conflict.
    let q_unsettled_bypass = baskrel_cart::quote(
        &[baskrel_cart::Line {
            id: 1,
            kind: baskrel_cart::Kind::Product {
                unit_price: Money::from_minor(1_000, Cad).per(1_i64),
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                eligible: true,
            },
            treatment: Treatment::Exempt,
        }],
        baskrel_cart::Promotion::PerLine {
            reductions: &[(1_u64, ExactAmount::from(Money::from_minor(100, Cad)))],
            settled: None,
        },
        RoundAt::Line,
    )
    .unwrap();
    let ord_unsettled_bypass = Order::new(
        q_unsettled_bypass,
        Stamp {
            actor: 7,
            at_ms: t0 + 215,
        },
    )
    .unwrap();
    let bypass_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(903),
                expected_basket_revision: Some(b_coup.revision()),
                order_id: 910_003,
                order_number: None,
                order: &ord_unsettled_bypass,
                line_metadata: &meta_fixed,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 901,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_c, &ctx_c)),
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 900,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 910_103,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 215,
                },
                request_key: "sale-910003-unsettled-bypass",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(bypass_err, Err(Error::Conflict)));

    // Missing coupon_rule rejected with Error::Invalid.
    let q_valid_c = quote_basket::<Cad, i64>(
        &b_coup,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&rule_c, &ctx_c)),
    )
    .unwrap();
    let meta_valid_c = metadata_from_quote(&q_valid_c.line_metadata);
    let ord_valid_c = Order::new(
        q_valid_c.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 220,
        },
    )
    .unwrap();
    let missing_quote_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(903),
                expected_basket_revision: Some(b_coup.revision()),
                order_id: 910_004,
                order_number: None,
                order: &ord_valid_c,
                line_metadata: &meta_valid_c,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 901,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 900,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 910_104,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 220,
                },
                request_key: "sale-910004-no-quote",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(missing_quote_err, Err(Error::Invalid)));

    // Basketless Applied::PerLine with coupon: None rejected as Unauthorized.
    let per_line_no_coupon = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 910_004,
                order_number: None,
                order: &ord_valid_c,
                line_metadata: &meta_valid_c,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 900,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 910_104,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 220,
                },
                request_key: "sale-910004-no-coupon",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(
        per_line_no_coupon,
        Err(Error::Pos(baskrel_pos::Error::Unauthorized))
    ));

    // Minor: FakeCouponUsage rejects changed customer_id or expected_rule_revision on replay.
    let usage_req = CouponUsageRequest {
        store,
        order_id: 990_001,
        coupon_id: 901,
        customer_id: Some(12),
        expected_rule_revision: Some(3),
        request_key: "usage-990001".into(),
        at_ms: t0 + 230,
    };
    transaction(&mut db, async |tx| {
        coupons
            .reserve_usage(tx, &usage_req)
            .await
            .map_err(Error::CouponUsage)?;
        let changed_cust = coupons
            .reserve_usage(
                tx,
                &CouponUsageRequest {
                    customer_id: Some(99),
                    ..usage_req.clone()
                },
            )
            .await;
        assert!(matches!(changed_cust, Err(UsageError::Conflict)));
        let changed_rev = coupons
            .reserve_usage(
                tx,
                &CouponUsageRequest {
                    expected_rule_revision: Some(4),
                    ..usage_req.clone()
                },
            )
            .await;
        assert!(matches!(changed_rev, Err(UsageError::Conflict)));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // 4. C4: altered refund destination rejected when catalog priorities flip; paid abort without permit rejected.
    let (ord_mix, meta_mix) = make_cat_order(var_a, 1_000, t0 + 300);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 910_005,
                order_number: None,
                order: &ord_mix,
                line_metadata: &meta_mix,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[
                    TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 500,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 910_105,
                    },
                    TenderSplitEntry {
                        tender_code: "card".into(),
                        amount_minor: 500,
                        external_ref: Some("T-910".into()),
                        gift_card_digest: None,
                        payment_id: 910_106,
                    },
                ],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 300,
                },
                request_key: "sale-910005-mix",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    let flipped_catalog = TenderCatalog::new(vec![
        TenderSpec {
            code: "cash".into(),
            kind: TenderKind::Cash,
            label: "Cash".into(),
            accepts_change: true,
            cash_rounding_eligible: true,
            reclassifiable: true,
            refund_priority: 20,
            enabled: true,
        },
        TenderSpec {
            code: "card".into(),
            kind: TenderKind::ExternalTerminal,
            label: "Card".into(),
            accepts_change: false,
            cash_rounding_eligible: false,
            reclassifiable: true,
            refund_priority: 10,
            enabled: true,
        },
    ])
    .unwrap();
    let redirected_err = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 910_005,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &flipped_catalog,
                refund_payment_ids: &[910_115, 910_116],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 350,
                },
                request_key: "ret-910005-flipped",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                3,
                910_005,
                1,
                1_000,
                ReturnDisposition::Restock,
                1_000,
                vec![
                    (910_105, "cash".into(), 500, 500),
                    (910_106, "card".into(), 500, 0),
                ],
                7,
            ),
            |_l, _u| key_a,
        )
        .await
    })
    .await;
    assert!(matches!(
        redirected_err,
        Err(Error::Pos(baskrel_pos::Error::Unauthorized))
    ));

    // 5. Inter-leg order edit rejected in complete_partial_sale (C3/C6).
    let (ord_edit, meta_edit) = make_cat_order(var_a, 1_000, t0 + 400);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 910_006,
                order_number: None,
                order: &ord_edit,
                line_metadata: &meta_edit,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 200,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 910_107,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 400,
                },
                request_key: "sale-910006-edit",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        orders::apply(
            tx,
            910_006,
            Cad,
            orders::Command {
                id: 50,
                expected: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 410,
                },
                action: baskrel_orders::Action::Reduce {
                    line_id: 1,
                    quantity: Quantity::from_thousandths(500, 1_i64),
                    reason: Reason::CustomerRequest,
                },
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let inter_leg_err = transaction(&mut db, async |tx| {
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: s1.id(),
                order_id: 910_006,
                currency: Cad,
                expected_order_revision: 2,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 300,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 910_108,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 60,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 420,
                },
                request_key: "sale-910006-edit-l2",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await;
    assert!(matches!(inter_leg_err, Err(Error::Conflict)));

    // 6. Paid abort without permit rejected (C4); extra unused refund_ids rejected (I4).
    let no_permit_abort = transaction(&mut db, async |tx| {
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: s1.id(),
                order_id: 910_006,
                currency: Cad,
                expected_order_revision: 2,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[CapturedRefundId {
                    capture_payment_id: 910_107,
                    refund_payment_id: 910_109,
                }],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 70,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 430,
                },
                request_key: "abort-910006-nopermit",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(
        no_permit_abort,
        Err(Error::Pos(baskrel_pos::Error::Unauthorized))
    ));
    let extra_refund_abort = transaction(&mut db, async |tx| {
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: s1.id(),
                order_id: 910_006,
                currency: Cad,
                expected_order_revision: 2,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[
                    CapturedRefundId {
                        capture_payment_id: 910_107,
                        refund_payment_id: 910_109,
                    },
                    CapturedRefundId {
                        capture_payment_id: 999_999,
                        refund_payment_id: 910_110,
                    },
                ],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 70,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 430,
                },
                request_key: "abort-910006-extra",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            Some(abort_paid_permit(
                store,
                register_id,
                s1.id(),
                2,
                910_006,
                200,
                vec![(910_107, "cash".into(), 200, 200)],
                7,
            )),
        )
        .await
    })
    .await;
    assert!(matches!(extra_refund_abort, Err(Error::Invalid)));

    // 7. Gift-card leg-1 replay after completion AND after abort (I1).
    let (ord_gc_ok, meta_gc_ok) = make_cat_order(var_a, 800, t0 + 500);
    let (ord_gc_ab, meta_gc_ab) = make_cat_order(var_a, 800, t0 + 600);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 910_007,
                order_number: None,
                order: &ord_gc_ok,
                line_metadata: &meta_gc_ok,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "gift_card".into(),
                    amount_minor: 300,
                    external_ref: None,
                    gift_card_digest: Some(gc_1),
                    payment_id: 910_201,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 500,
                },
                request_key: "sale-910007-l1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: s1.id(),
                order_id: 910_007,
                currency: Cad,
                expected_order_revision: 0,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 500,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 910_202,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 510,
                },
                request_key: "sale-910007-l2",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await?;
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 910_008,
                order_number: None,
                order: &ord_gc_ab,
                line_metadata: &meta_gc_ab,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "gift_card".into(),
                    amount_minor: 300,
                    external_ref: None,
                    gift_card_digest: Some(gc_2),
                    payment_id: 910_301,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 600,
                },
                request_key: "sale-910008-l1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: s1.id(),
                order_id: 910_008,
                currency: Cad,
                expected_order_revision: 0,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 610,
                },
                request_key: "abort-910008",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            NO_PERMIT,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    // Replay leg 1 of completed and aborted gift-card partial sales.
    let gc_l1_completed = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 910_007,
                order_number: None,
                order: &ord_gc_ok,
                line_metadata: &meta_gc_ok,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "gift_card".into(),
                    amount_minor: 300,
                    external_ref: None,
                    gift_card_digest: Some(gc_1),
                    payment_id: 910_201,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 500,
                },
                request_key: "sale-910007-l1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(gc_l1_completed.replayed);
    assert_eq!(gc_l1_completed.state, SaleState::Completed);
    let gc_l1_aborted = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 910_008,
                order_number: None,
                order: &ord_gc_ab,
                line_metadata: &meta_gc_ab,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "gift_card".into(),
                    amount_minor: 300,
                    external_ref: None,
                    gift_card_digest: Some(gc_2),
                    payment_id: 910_301,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 600,
                },
                request_key: "sale-910008-l1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(gc_l1_aborted.replayed);
    assert_eq!(gc_l1_aborted.state, SaleState::Aborted);

    // 8. Complete replay after FULL restock (I11) AND return replay after session closes (C9)
    //    AND abort replay after session closes with no extra variance IDs (I4).
    transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 910_007,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[910_211, 910_212],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 650,
                },
                request_key: "ret-910007-restock",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                3,
                910_007,
                1,
                1_000,
                ReturnDisposition::Restock,
                800,
                vec![
                    (910_202, "cash".into(), 500, 500),
                    (910_201, "gift_card".into(), 300, 0),
                ],
                7,
            ),
            |_l, _u| key_a,
        )
        .await
    })
    .await
    .unwrap();
    let l2_after_restock = transaction(&mut db, async |tx| {
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: s1.id(),
                order_id: 910_007,
                currency: Cad,
                expected_order_revision: 0,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 500,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 910_202,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 510,
                },
                request_key: "sale-910007-l2",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await
    .unwrap();
    assert!(l2_after_restock.replayed);
    assert_eq!(
        l2_after_restock.stock_state,
        Some(baskrel_inventory::State::Restocked)
    );

    // 9. Rounding-ineligible cash capture (100c) under nickel policy: 2c partial return refunds 2c (not 0c).
    let exact_cash_catalog = TenderCatalog::new(vec![TenderSpec {
        code: "cash_exact".into(),
        kind: TenderKind::Cash,
        label: "Cash Exact".into(),
        accepts_change: true,
        cash_rounding_eligible: false,
        reclassifiable: true,
        refund_priority: 10,
        enabled: true,
    }])
    .unwrap();
    let mut b_inel = CounterBasket::new(905, store, register_id).unwrap();
    b_inel
        .add_line(catalog_line(1, var_a as u64, 2, 50))
        .unwrap();
    let q_inel =
        quote_basket::<Cad, i64>(&b_inel, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
    let meta_inel = metadata_from_quote(&q_inel.line_metadata);
    let ord_inel = Order::new(
        q_inel.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 700,
        },
    )
    .unwrap();
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 910_009,
                order_number: None,
                order: &ord_inel,
                line_metadata: &meta_inel,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(50_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash_exact".into(),
                    amount_minor: 100,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 910_401,
                }],
                catalog: &exact_cash_catalog,
                rounding: CashRoundingPolicy::NearestIncrement { increment_minor: 5 },
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 700,
                },
                request_key: "sale-910009-inel",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 910_009,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 2,
                expected_stock_revision: 0,
                catalog: &exact_cash_catalog,
                refund_payment_ids: &[910_402],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 710,
                },
                request_key: "ret-910009-inel-2c",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                2,
                910_009,
                1,
                1_000,
                ReturnDisposition::Restock,
                2,
                vec![(910_401, "cash_exact".into(), 2, 2)],
                7,
            ),
            |_l, _u| key_a,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let inel_refund: (i64, i64, i64) = sqlx::query_as(
        "SELECT tendered_minor, applied_minor, rounding_delta_minor
         FROM baskrel_pos.sale_tenders WHERE store_id = $1 AND payment_id = 910402",
    )
    .bind(store as i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(inel_refund, (2, 2, 0));

    // Close session 901; confirm abort replay AND return replay succeed after closure!
    let s1_now = transaction(&mut db, async |tx| load_session(tx, store, 901).await)
        .await
        .unwrap();
    transaction(&mut db, async |tx| {
        close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id: 901,
                expected_revision: s1_now.revision(),
                actor: 7,
                at_ms: t0 + 1_000,
                closed_local_day: "2026-03-17",
                counted_cash_minor: Some(s1_now.expected_cash_minor().unwrap()),
                closing_note: None,
            },
        )
        .await
    })
    .await
    .unwrap();

    // Return replay after session 901 closed (C9) succeeds cleanly.
    let ret_after_close = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: 901,
                order_id: 910_007,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[910_211, 910_212],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 650,
                },
                request_key: "ret-910007-restock",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                901,
                3,
                910_007,
                1,
                1_000,
                ReturnDisposition::Restock,
                800,
                vec![
                    (910_202, "cash".into(), 500, 500),
                    (910_201, "gift_card".into(), 300, 0),
                ],
                7,
            ),
            |_l, _u| key_a,
        )
        .await
    })
    .await
    .unwrap();
    assert!(ret_after_close.replayed);

    // Abort replay after session 901 closed succeeds with original empty variance_ids,
    // and rejects extra fabricated variance_ids (I4).
    let abort_replay_ok = transaction(&mut db, async |tx| {
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: 901,
                order_id: 910_008,
                currency: Cad,
                expected_order_revision: 0,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 610,
                },
                request_key: "abort-910008",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(abort_replay_ok.replayed);
    let abort_replay_extra_var = transaction(&mut db, async |tx| {
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: 901,
                order_id: 910_008,
                currency: Cad,
                expected_order_revision: 0,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[],
                variance_ids: &[999],
                variance_reason: Some("Bogus"),
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 610,
                },
                request_key: "abort-910008",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(abort_replay_extra_var, Err(Error::Conflict)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn fix_pass_2_z_close_and_concurrency_regressions() {
    let mut db = connect_all().await;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let store = 1010;
    let register_id = 1;
    let location = 1;
    let variant = 59_010_i64;
    let variant_2 = 59_011_i64;
    let key = StockKey { location, variant };
    let key_2 = StockKey {
        location,
        variant: variant_2,
    };
    let cfg = register_cfg(store, register_id);
    let cfg_2 = register_cfg(store, 2);
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let nickel = CashRoundingPolicy::NearestIncrement { increment_minor: 5 };
    let t0 = 1_773_800_000_000_i64;
    let stock_exp = db_now_ms(&mut db).await + 900_000;

    let s1 = transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[
                Quantity::from_thousandths(20_000, key),
                Quantity::from_thousandths(20_000, key_2),
            ],
        )
        .await
        .unwrap();
        register_device(tx, &cfg).await?;
        register_device(tx, &cfg_2).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 911,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-03-18",
                opening_float_minor: Some(5_000),
                request_key: "s911-open",
            },
        )
        .await
    })
    .await
    .unwrap();

    // Sell one 800c cash item and one 2c cash item (rounded to 0c collected).
    let make_item = |price: i64, at_ms: i64| {
        let mut b = CounterBasket::new(1, store, register_id).unwrap();
        b.add_line(catalog_line(1, variant as u64, price, 1))
            .unwrap();
        let q = quote_basket::<Cad, i64>(&b, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
        let meta = metadata_from_quote(&q.line_metadata);
        (
            Order::new(q.cart_quote, Stamp { actor: 7, at_ms }).unwrap(),
            meta,
        )
    };
    let (ord_800, meta_800) = make_item(800, t0 + 100);
    let (ord_2c, meta_2c) = make_item(2, t0 + 200);
    let sl_1 = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, key),
    }];
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 920_001,
                order_number: None,
                order: &ord_800,
                line_metadata: &meta_800,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 800,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 920_101,
                }],
                catalog: &catalog,
                rounding: nickel,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 100,
                },
                request_key: "sale-920001",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 920_002,
                order_number: None,
                order: &ord_2c,
                line_metadata: &meta_2c,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 0,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 920_201,
                }],
                catalog: &catalog,
                rounding: nickel,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 200,
                },
                request_key: "sale-920002-2c",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Close session 911.
    let s1_now = transaction(&mut db, async |tx| load_session(tx, store, 911).await)
        .await
        .unwrap();
    let s1_closed = transaction(&mut db, async |tx| {
        close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id: 911,
                expected_revision: s1_now.revision(),
                actor: 7,
                at_ms: t0 + 1_000,
                closed_local_day: "2026-03-18",
                counted_cash_minor: Some(5_800),
                closing_note: None,
            },
        )
        .await
    })
    .await
    .unwrap();
    let closed_rev = s1_closed.summary.revision;

    // 1. C7: prepare Z-close, append offsetting +100 and -100 adjustments -> stale fingerprint rejected!
    let prepared = transaction(&mut db, async |tx| {
        prepare_z_close(
            tx,
            &PrepareZCloseRequest {
                store,
                register_id,
                session_id: 911,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                document: b"Z911".to_vec(),
            },
        )
        .await
    })
    .await
    .unwrap();
    transaction(&mut db, async |tx| {
        for (vid, delta, key_s) in [(920_801_u64, 100_i64, "v-plus"), (920_802, -100, "v-minus")] {
            record_post_close_variance(
                tx,
                &PostCloseVariance {
                    id: vid,
                    store,
                    register_id,
                    session_id: 911,
                    order_id: None,
                    tender_code: None,
                    delta_minor: delta,
                    reason: "Offsetting adj".into(),
                    recorded_by: 7,
                    at_ms: t0 + 1_200,
                },
                *b"CAD",
                None,
                None,
                key_s,
                variance_permit(store, register_id, 911, closed_rev, None, None, delta, 7),
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let stale_offset_err = transaction(&mut db, async |tx| {
        archive_z_close(
            tx,
            &ArchiveZCloseRequest {
                store,
                register_id,
                session_id: 911,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                actor: 7,
                now_ms: t0 + 2_000,
                document: b"Z911".to_vec(),
                expected_fingerprint: prepared.fingerprint,
            },
        )
        .await
    })
    .await;
    assert!(matches!(stale_offset_err, Err(Error::Report(_))));

    // Re-prepare & archive cleanly before post-archive adjustments.
    let _archived = transaction(&mut db, async |tx| {
        prepare_and_archive(
            tx,
            store,
            register_id,
            911,
            "z-close",
            7,
            t0 + 2_000,
            b"Z911".to_vec(),
        )
        .await
    })
    .await
    .unwrap();

    // 2. C8 + Minor: zero-physical-payout 2c -> 0c post-close credit creates a variance row (delta_minor = 0)
    //    AND preserves order_id/tender_code in Key::RegisterVariance evidence facts.
    let zero_phys_ret = transaction(&mut db, async |tx| {
        let rcpt = return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: 911,
                order_id: 920_002,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 2,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[920_202],
                variance_ids: &[920_803],
                variance_reason: Some("Post-close 2c rounded"),
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_200,
                },
                request_key: "ret-920002-2c",
            },
            &gift_cards,
            return_permit_with_cutoff(
                store,
                register_id,
                911,
                2,
                920_002,
                1,
                1_000,
                ReturnDisposition::Restock,
                2,
                true,
                Some("Post-close 2c rounded"),
                vec![(920_201, "cash".into(), 2, 0)],
                7,
            ),
            |_l, _u| key,
        )
        .await?;
        assert_eq!(rcpt.post_close_variances.len(), 1);
        assert_eq!(rcpt.post_close_variances[0].delta_minor, 0);
        assert!(rcpt.post_close_variances[0].reason.contains("2"));
        append_variance_evidence(tx, &rcpt.post_close_variances[0], b"VAR-920803".to_vec()).await?;
        Ok::<_, Error>(rcpt)
    })
    .await
    .unwrap();
    let ev_var = transaction(&mut db, async |tx| {
        evidence::load(
            tx,
            evidence::Key::RegisterVariance {
                store,
                register: register_id,
                session: 911,
                variance: zero_phys_ret.post_close_variances[0].id,
            },
        )
        .await
        .map_err(Error::Evidence)
    })
    .await
    .unwrap()
    .unwrap();
    let ev_json: serde_json::Value = serde_json::from_slice(&ev_var.facts).unwrap();
    assert_eq!(ev_json["order_id"], 920_002);
    assert_eq!(ev_json["tender_code"], "cash");

    // 3. I6: post-archive reclassification sets post_close = true and flags Discrepancy
    //    even on a fresh session with zero other variances!
    let s2 = transaction(&mut db, async |tx| {
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 912,
                config: &cfg,
                actor: 7,
                at_ms: t0 + 3_000,
                local_day: "2026-03-19",
                opening_float_minor: Some(0),
                request_key: "s912-open",
            },
        )
        .await
    })
    .await
    .unwrap();
    let (ord_rc, meta_rc) = make_item(500, t0 + 3_100);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s2.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 920_003,
                order_number: None,
                order: &ord_rc,
                line_metadata: &meta_rc,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 500,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 920_301,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_100,
                },
                request_key: "sale-920003-rc",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    let s2_now = transaction(&mut db, async |tx| load_session(tx, store, 912).await)
        .await
        .unwrap();
    transaction(&mut db, async |tx| {
        close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id: 912,
                expected_revision: s2_now.revision(),
                actor: 7,
                at_ms: t0 + 4_000,
                closed_local_day: "2026-03-19",
                counted_cash_minor: Some(500),
                closing_note: None,
            },
        )
        .await?;
        prepare_and_archive(
            tx,
            store,
            register_id,
            912,
            "z-close",
            7,
            t0 + 4_500,
            b"Z912".to_vec(),
        )
        .await?;
        reclassify_tender(
            tx,
            &ReclassifyRequest {
                store,
                order_id: 920_003,
                reclassification: &TenderReclassification {
                    id: 920_901,
                    payment_id: 920_301,
                    from_tender_code: "cash".into(),
                    to_tender_code: "card".into(),
                    amount_minor: 500,
                    reason: "Post-archive miskey".into(),
                    actor: 7,
                    at_ms: t0 + 5_000,
                },
                catalog: &catalog,
                request_key: "reclass-920003-post",
            },
            reclassify_permit_with_cutoff(
                store,
                register_id,
                912,
                2,
                920_003,
                920_301,
                "cash",
                "card",
                500,
                true,
                7,
            ),
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let is_post_close: bool = sqlx::query_scalar(
        "SELECT post_close FROM baskrel_pos.tender_reclassifications
         WHERE store_id = $1 AND request_key = 'reclass-920003-post'",
    )
    .bind(store as i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert!(is_post_close);
    let recon_912 = transaction(&mut db, async |tx| {
        build_reconciliation(
            tx,
            store,
            "z-close",
            "2026-03-19",
            &DailyCompletionSummary {
                store,
                day: "2026-03-19".into(),
                currency: "CAD".into(),
                start_ms: t0 + 3_000,
                end_ms: t0 + 4_000,
                gross_completed_minor: 500,
                refunds_minor: 0,
                tenders: vec![TenderBucketTotal {
                    tender_code: "cash".into(),
                    captures_minor: 500,
                    refunds_minor: 0,
                    net_minor: 500,
                }],
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(recon_912.status, ReconciliationStatus::Discrepancy);

    // 4. Concurrency: [A, B] vs [B, A] refund identity collision AND
    //    complete_request_key <-> sale_legs(K) cross-table collision complete without deadlock!
    let s3 = transaction(&mut db, async |tx| {
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 913,
                config: &cfg,
                actor: 7,
                at_ms: t0 + 6_000,
                local_day: "2026-03-20",
                opening_float_minor: Some(0),
                request_key: "s913-open",
            },
        )
        .await
    })
    .await
    .unwrap();
    let s4 = transaction(&mut db, async |tx| {
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 914,
                config: &cfg_2,
                actor: 7,
                at_ms: t0 + 6_000,
                local_day: "2026-03-20",
                opening_float_minor: Some(0),
                request_key: "s914-open",
            },
        )
        .await
    })
    .await
    .unwrap();
    let make_item_reg = |reg: u64, var: i64, price: i64, at_ms: i64| {
        let mut b = CounterBasket::new(1, store, reg).unwrap();
        b.add_line(catalog_line(1, var as u64, price, 1)).unwrap();
        let q = quote_basket::<Cad, i64>(&b, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
        let meta = metadata_from_quote(&q.line_metadata);
        (
            Order::new(q.cart_quote, Stamp { actor: 7, at_ms }).unwrap(),
            meta,
        )
    };
    let sl_2 = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, key_2),
    }];
    let (ord_ref1, meta_ref1) = make_item_reg(1, variant, 600, t0 + 6_100);
    let (ord_ref2, meta_ref2) = make_item_reg(2, variant_2, 600, t0 + 6_200);
    let (ord_k_part, meta_k_part) = make_item_reg(1, variant, 600, t0 + 6_300);
    let (ord_k_full, meta_k_full) = make_item_reg(2, variant_2, 600, t0 + 6_400);
    transaction(&mut db, async |tx| {
        for (reg, sess, oid, ord, meta, sl, p1, p2, key_s) in [
            (
                1_u64,
                s3.id(),
                920_011_i64,
                &ord_ref1,
                &meta_ref1,
                &sl_1[..],
                920_501_u64,
                920_502_u64,
                "sale-920011",
            ),
            (
                2,
                s4.id(),
                920_012,
                &ord_ref2,
                &meta_ref2,
                &sl_2[..],
                920_503,
                920_504,
                "sale-920012",
            ),
        ] {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id: reg,
                    session_id: sess,
                    basket_id: None,
                    expected_basket_revision: None,
                    order_id: oid,
                    order_number: None,
                    order: ord,
                    line_metadata: meta,
                    channel: "pos",
                    stock_lines: sl,
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: None,
                    entries: &[
                        TenderSplitEntry {
                            tender_code: "cash".into(),
                            amount_minor: 300,
                            external_ref: None,
                            gift_card_digest: None,
                            payment_id: p1,
                        },
                        TenderSplitEntry {
                            tender_code: "card".into(),
                            amount_minor: 300,
                            external_ref: Some("T-500".into()),
                            gift_card_digest: None,
                            payment_id: p2,
                        },
                    ],
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: t0 + 6_200,
                    },
                    request_key: key_s,
                },
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await?;
        }
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s3.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 920_013,
                order_number: None,
                order: &ord_k_part,
                line_metadata: &meta_k_part,
                channel: "pos",
                stock_lines: &sl_1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 200,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 920_510,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 6_300,
                },
                request_key: "sale-920013-l1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Concurrent returns claiming refund identities [A, B] vs [B, A].
    let mut c1 = PgConnection::connect(&url).await.unwrap();
    let mut c2 = PgConnection::connect(&url).await.unwrap();
    let cat1 = catalog.clone();
    let cat2 = catalog.clone();
    let gc1 = gift_cards.clone();
    let gc2 = gift_cards.clone();
    let (r1, r2) = tokio::join!(
        async move {
            transaction(&mut c1, async |tx| {
                return_pos_line(
                    tx,
                    &PosReturnRequest {
                        store,
                        session_id: 913,
                        order_id: 920_011,
                        currency: Cad,
                        line_id: 1,
                        quantity: Quantity::from_thousandths(1_000, 1_i64),
                        disposition: ReturnDisposition::Restock,
                        expected_order_revision: 3,
                        expected_stock_revision: 0,
                        catalog: &cat1,
                        refund_payment_ids: &[920_601, 920_602],
                        variance_ids: &[],
                        variance_reason: None,
                        base_command_id: 10,
                        stamp: Stamp {
                            actor: 7,
                            at_ms: t0 + 6_500,
                        },
                        request_key: "ret-col-1",
                    },
                    &gc1,
                    return_permit(
                        store,
                        register_id,
                        913,
                        3,
                        920_011,
                        1,
                        1_000,
                        ReturnDisposition::Restock,
                        600,
                        vec![
                            (920_501, "cash".into(), 300, 300),
                            (920_502, "card".into(), 300, 0),
                        ],
                        7,
                    ),
                    |_l, _u| key,
                )
                .await
            })
            .await
        },
        async move {
            transaction(&mut c2, async |tx| {
                return_pos_line(
                    tx,
                    &PosReturnRequest {
                        store,
                        session_id: 914,
                        order_id: 920_012,
                        currency: Cad,
                        line_id: 1,
                        quantity: Quantity::from_thousandths(1_000, 1_i64),
                        disposition: ReturnDisposition::Restock,
                        expected_order_revision: 3,
                        expected_stock_revision: 0,
                        catalog: &cat2,
                        refund_payment_ids: &[920_602, 920_601],
                        variance_ids: &[],
                        variance_reason: None,
                        base_command_id: 10,
                        stamp: Stamp {
                            actor: 7,
                            at_ms: t0 + 6_500,
                        },
                        request_key: "ret-col-2",
                    },
                    &gc2,
                    return_permit(
                        store,
                        2,
                        914,
                        3,
                        920_012,
                        1,
                        1_000,
                        ReturnDisposition::Restock,
                        600,
                        vec![
                            (920_503, "cash".into(), 300, 300),
                            (920_504, "card".into(), 300, 0),
                        ],
                        7,
                    ),
                    |_l, _u| key_2,
                )
                .await
            })
            .await
        }
    );
    assert_eq!(usize::from(r1.is_ok()) + usize::from(r2.is_ok()), 1);
    let collision_err = r1.err().or_else(|| r2.err()).expect("one loser");
    let is_specific_collision = matches!(
        &collision_err,
        Error::Conflict
            | Error::Order(baskrel_orders_postgres::Error::Payment(
                baskrel_payments_postgres::Error::Conflict
            ))
    ) || matches!(
        &collision_err,
        Error::Order(baskrel_orders_postgres::Error::Payment(
            baskrel_payments_postgres::Error::Database(db_err)
        )) if db_err
            .as_database_error()
            .and_then(|d| d.code())
            .as_deref()
            == Some("23505")
    );
    assert!(
        is_specific_collision,
        "expected unique-violation (23505) or Conflict, got {collision_err:?}"
    );

    // Concurrent full commit_sale vs complete_partial_sale sharing request_key K.
    let mut k1 = PgConnection::connect(&url).await.unwrap();
    let mut k2 = PgConnection::connect(&url).await.unwrap();
    let catk1 = catalog.clone();
    let catk2 = catalog.clone();
    let coupk1 = coupons.clone();
    let coupk2 = coupons.clone();
    let gck1 = gift_cards.clone();
    let gck2 = gift_cards.clone();
    let (rk1, rk2) = tokio::join!(
        async move {
            transaction(&mut k1, async |tx| {
                commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: 2,
                        session_id: 914,
                        basket_id: None,
                        expected_basket_revision: None,
                        order_id: 920_014,
                        order_number: None,
                        order: &ord_k_full,
                        line_metadata: &meta_k_full,
                        channel: "pos",
                        stock_lines: &sl_2,
                        bundle_lines: &[],
                        stock_expires_ms: stock_exp,
                        shortfall_overrides: &[],
                        coupon: None,
                        coupon_rule: None,
                        tier_purchase: None,
                        entries: &[TenderSplitEntry {
                            tender_code: "cash".into(),
                            amount_minor: 600,
                            external_ref: None,
                            gift_card_digest: None,
                            payment_id: 920_520,
                        }],
                        catalog: &catk1,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 1,
                        stamp: Stamp {
                            actor: 7,
                            at_ms: t0 + 6_600,
                        },
                        request_key: "shared-leg-key-920",
                    },
                    &coupk1,
                    &gck1,
                    &DenyAllBundles,
                    NO_PERMIT,
                )
                .await
            })
            .await
        },
        async move {
            transaction(&mut k2, async |tx| {
                complete_partial_sale::<Cad, i64, _, _>(
                    tx,
                    &CompletePartialRequest {
                        store,
                        session_id: 913,
                        order_id: 920_013,
                        currency: Cad,
                        expected_order_revision: 1,
                        remaining_entries: &[TenderSplitEntry {
                            tender_code: "cash".into(),
                            amount_minor: 400,
                            external_ref: None,
                            gift_card_digest: None,
                            payment_id: 920_521,
                        }],
                        catalog: &catk2,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 10,
                        stamp: Stamp {
                            actor: 7,
                            at_ms: t0 + 6_600,
                        },
                        request_key: "shared-leg-key-920",
                        unit: PhantomData,
                    },
                    &coupk2,
                    &gck2,
                )
                .await
            })
            .await
        }
    );
    assert_eq!(usize::from(rk1.is_ok()) + usize::from(rk2.is_ok()), 1);
    assert!(matches!(
        rk1.err().or_else(|| rk2.err()),
        Some(Error::Conflict)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn fix_pass_3_regressions() {
    use baskrel_inventory::Adjustment as InvAdj;
    use baskrel_inventory_postgres::{Edit as InvEdit, adjust as inv_adjust};
    use sha2::{Digest, Sha256};

    let mut db = connect_all().await;
    let store = 1011;
    let register_id = 1;
    let location = 1;
    let var_a = 61_001_i64;
    let var_b = 61_002_i64;
    let key_a = StockKey {
        location,
        variant: var_a,
    };
    let key_b = StockKey {
        location,
        variant: var_b,
    };
    let cfg = register_cfg(store, register_id);
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let t0 = 1_774_000_000_000_i64;
    let stock_exp = db_now_ms(&mut db).await + 900_000;

    let s1 = transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[
                Quantity::from_thousandths(20_000, key_a),
                Quantity::from_thousandths(20_000, key_b),
                Quantity::from_thousandths(
                    10_000,
                    StockKey {
                        location: 2,
                        variant: var_a,
                    },
                ),
            ],
        )
        .await
        .unwrap();
        register_device(tx, &cfg).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 951,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-03-21",
                opening_float_minor: Some(5_000),
                request_key: "s951-open",
            },
        )
        .await
    })
    .await
    .unwrap();

    // 1. Critical #1: [B, A] vs [A, B] line-order coupon test binds reductions by line_id
    //    and rejects forged/swapped discounts.
    let mut b_ab = CounterBasket::new(951_001, store, register_id).unwrap();
    b_ab.add_line(catalog_line(1, var_a as u64, 1_000, 1))
        .unwrap();
    b_ab.add_line(catalog_line(2, var_b as u64, 1_000, 1))
        .unwrap();
    b_ab.set_coupon(951).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b_ab, None).await)
        .await
        .unwrap();

    let mut rule_a_only = Rule::new(951, Cad, Benefit::Percent(1_000));
    rule_a_only.products = vec![var_a as u64];
    coupons.register_rule(store, &rule_a_only, 1, true);
    let ctx_ab = Context {
        now: (t0 + 100).div_euclid(1_000),
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(2_000, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let cart_ba = [
        baskrel_cart::Line {
            id: 2,
            kind: baskrel_cart::Kind::Product {
                unit_price: Money::from_minor(1_000, Cad).per(1_i64),
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                eligible: true,
            },
            treatment: Treatment::Exempt,
        },
        baskrel_cart::Line {
            id: 1,
            kind: baskrel_cart::Kind::Product {
                unit_price: Money::from_minor(1_000, Cad).per(1_i64),
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                eligible: true,
            },
            treatment: Treatment::Exempt,
        },
    ];
    let forged_red = [
        (2_u64, ExactAmount::from(Money::from_minor(100, Cad))),
        (1_u64, ExactAmount::from(Money::from_minor(0, Cad))),
    ];
    let q_forged = baskrel_cart::quote(
        &cart_ba,
        baskrel_cart::Promotion::PerLine {
            reductions: &forged_red,
            settled: Some(Money::from_minor(100, Cad)),
        },
        RoundAt::Line,
    )
    .unwrap();
    let ord_forged = Order::new(
        q_forged,
        Stamp {
            actor: 7,
            at_ms: t0 + 100,
        },
    )
    .unwrap();
    let meta_ba = [
        LineMetadata {
            line_id: 2,
            sku: Some(format!("SKU-{var_b}")),
            label: Some(format!("Item {var_b}")),
            description: format!("Item {var_b}"),
        },
        LineMetadata {
            line_id: 1,
            sku: Some(format!("SKU-{var_a}")),
            label: Some(format!("Item {var_a}")),
            description: format!("Item {var_a}"),
        },
    ];
    let sl_ab = [
        StockLine {
            line_id: 1,
            stock: Quantity::from_thousandths(1_000, key_a),
        },
        StockLine {
            line_id: 2,
            stock: Quantity::from_thousandths(1_000, key_b),
        },
    ];
    let forged_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(951_001),
                expected_basket_revision: Some(b_ab.revision()),
                order_id: 951_001,
                order_number: None,
                order: &ord_forged,
                line_metadata: &meta_ba,
                channel: "pos",
                stock_lines: &sl_ab,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 951,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_a_only, &ctx_ab)),
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 1_900,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 951_101,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 100,
                },
                request_key: "sale-951001-forged",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(forged_err, Err(Error::Conflict)));

    // Legitimate [B, A] order with reductions matched by line_id (B=0, A=100) succeeds!
    let valid_red = [
        (2_u64, ExactAmount::from(Money::from_minor(0, Cad))),
        (1_u64, ExactAmount::from(Money::from_minor(100, Cad))),
    ];
    let q_valid_ba = baskrel_cart::quote(
        &cart_ba,
        baskrel_cart::Promotion::PerLine {
            reductions: &valid_red,
            settled: Some(Money::from_minor(100, Cad)),
        },
        RoundAt::Line,
    )
    .unwrap();
    let ord_valid_ba = Order::new(
        q_valid_ba,
        Stamp {
            actor: 7,
            at_ms: t0 + 110,
        },
    )
    .unwrap();
    let ok_ba = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(951_001),
                expected_basket_revision: Some(b_ab.revision()),
                order_id: 951_001,
                order_number: None,
                order: &ord_valid_ba,
                line_metadata: &meta_ba,
                channel: "pos",
                stock_lines: &sl_ab,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 951,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_a_only, &ctx_ab)),
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 1_900,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 951_101,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 110,
                },
                request_key: "sale-951001-valid-ba",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(ok_ba.state, SaleState::Completed);

    // 2. Critical #2a: wrong location_id rejected strictly BEFORE reservation.
    let make_ord = |price: i64, qty: u32, at_ms: i64| {
        let mut b = CounterBasket::new(1, store, register_id).unwrap();
        b.add_line(catalog_line(1, var_a as u64, price, qty))
            .unwrap();
        let q = quote_basket::<Cad, i64>(&b, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
        let meta = metadata_from_quote(&q.line_metadata);
        (
            Order::new(q.cart_quote, Stamp { actor: 7, at_ms }).unwrap(),
            meta,
        )
    };
    let (ord_loc, meta_loc) = make_ord(500, 1, t0 + 150);
    let wrong_loc_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 951_002,
                order_number: None,
                order: &ord_loc,
                line_metadata: &meta_loc,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(
                        1_000,
                        StockKey {
                            location: 2,
                            variant: var_a,
                        },
                    ),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 500,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 951_102,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 150,
                },
                request_key: "sale-951002-wrong-loc",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(wrong_loc_err, Err(Error::Invalid)));
    let res_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_inventory.reservations WHERE request_key = 'sale-951002-wrong-loc'",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(res_count, 0);

    // 3. Critical #2b: leg-2 complete_partial_sale rejects independently reduced reservation (remaining != demand).
    let (ord_p2, meta_p2) = make_ord(500, 2, t0 + 200);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 951_003,
                order_number: None,
                order: &ord_p2,
                line_metadata: &meta_p2,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(2_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 400,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 951_103,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 200,
                },
                request_key: "sale-951003-l1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        inv_adjust(
            tx,
            "sale-951003-l1",
            InvEdit {
                command: 901,
                expected: 0,
                state: baskrel_inventory::State::Held,
                kind: InvAdj::Release,
                quantity: Quantity::from_thousandths(1_000, key_a),
            },
        )
        .await
        .map_err(Error::Stock)?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let short_inv_complete = transaction(&mut db, async |tx| {
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: s1.id(),
                order_id: 951_003,
                currency: Cad,
                expected_order_revision: 1,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 600,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 951_104,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 210,
                },
                request_key: "sale-951003-l2",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await;
    assert!(matches!(short_inv_complete, Err(Error::Conflict)));

    // 4. External-ref SHA-256 digest only (no plaintext persisted in sale_tenders or sale_legs).
    let (ord_ext, meta_ext) = make_ord(600, 1, t0 + 250);
    let ext_raw = "1234567-0_1";
    let expected_digest: [u8; 32] = Sha256::digest(ext_raw.as_bytes()).into();
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 951_004,
                order_number: None,
                order: &ord_ext,
                line_metadata: &meta_ext,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[
                    TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 300,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 951_201,
                    },
                    TenderSplitEntry {
                        tender_code: "card".into(),
                        amount_minor: 300,
                        external_ref: Some(ext_raw.into()),
                        gift_card_digest: None,
                        payment_id: 951_202,
                    },
                ],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 250,
                },
                request_key: "sale-951004-ext",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    let stored_digest: Vec<u8> = sqlx::query_scalar(
        "SELECT external_ref_digest FROM baskrel_pos.sale_tenders
         WHERE store_id = $1 AND payment_id = 951202",
    )
    .bind(store as i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(stored_digest.as_slice(), expected_digest.as_slice());
    let leg_json: String = sqlx::query_scalar(
        "SELECT tenders_json::text FROM baskrel_pos.sale_legs
         WHERE store_id = $1 AND request_key = 'sale-951004-ext'",
    )
    .bind(store as i64)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert!(!leg_json.contains(ext_raw));

    // Pre-mutation refund-allocation check on open session: zero order revision added on mismatch.
    let wrong_alloc_ret = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 951_004,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[951_220, 951_210],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 260,
                },
                request_key: "ret-951004-wrong-alloc",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                s1.id(),
                3,
                951_004,
                1,
                1_000,
                ReturnDisposition::Restock,
                600,
                vec![(951_201, "cash".into(), 600, 600)],
                7,
            ),
            |_l, _u| key_a,
        )
        .await
    })
    .await;
    assert!(matches!(
        wrong_alloc_ret,
        Err(Error::Pos(baskrel_pos::Error::Unauthorized))
    ));
    let rev_after_rejected: i64 =
        sqlx::query_scalar("SELECT count(*) FROM baskrel_orders.revisions WHERE order_id = 951004")
            .fetch_one(&mut db)
            .await
            .unwrap();
    assert_eq!(rev_after_rejected, 3);

    // Prepare open-session return, abort, and reclassify permits BEFORE closing s1.
    let (ord_ab, meta_ab) = make_ord(500, 1, t0 + 270);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 951_005,
                order_number: None,
                order: &ord_ab,
                line_metadata: &meta_ab,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 200,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 951_301,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 270,
                },
                request_key: "sale-951005-ab",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();

    // Open-session sale dedicated to separate refund-session closure retry test.
    let (ord_sep, meta_sep) = make_ord(400, 1, t0 + 280);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 951_006,
                order_number: None,
                order: &ord_sep,
                line_metadata: &meta_sep,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 400,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 951_401,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 280,
                },
                request_key: "sale-951006-sep",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();

    // Close s1 now.
    let s1_now = transaction(&mut db, async |tx| load_session(tx, store, 951).await)
        .await
        .unwrap();
    let s1_closed = transaction(&mut db, async |tx| {
        close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id: 951,
                expected_revision: s1_now.revision(),
                actor: 7,
                at_ms: t0 + 1_000,
                closed_local_day: "2026-03-21",
                counted_cash_minor: Some(s1_now.expected_cash_minor().unwrap()),
                closing_note: None,
            },
        )
        .await
    })
    .await
    .unwrap();

    // 5. Critical #3: permits prepared with post_close: false rejected after session close,
    //    asserting unchanged state inside the transaction before rollback.
    let ret_stale_cutoff = transaction(&mut db, async |tx| {
        let err = return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: 951,
                order_id: 951_004,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[951_220, 951_210],
                variance_ids: &[951_807, 951_808],
                variance_reason: Some("Split closed return"),
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_100,
                },
                request_key: "ret-951004-split",
            },
            &gift_cards,
            return_permit_with_cutoff(
                store,
                register_id,
                951,
                3,
                951_004,
                1,
                1_000,
                ReturnDisposition::Restock,
                600,
                false,
                Some("Split closed return"),
                vec![
                    (951_201, "cash".into(), 300, 300),
                    (951_202, "card".into(), 300, 0),
                ],
                7,
            ),
            |_l, _u| key_a,
        )
        .await;
        assert!(matches!(
            err,
            Err(Error::Pos(baskrel_pos::Error::Unauthorized))
        ));
        let ret_rcpt_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_pos.return_receipts WHERE store_id = $1 AND request_key = 'ret-951004-split'",
        )
        .bind(store as i64)
        .fetch_one(&mut **tx)
        .await
        .unwrap();
        assert_eq!(ret_rcpt_count, 0);
        let stale_var_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_pos.post_close_variances WHERE store_id = $1 AND variance_id IN (951807, 951808)",
        )
        .bind(store as i64)
        .fetch_one(&mut **tx)
        .await
        .unwrap();
        assert_eq!(stale_var_count, 0);
        let ord_951004 = orders::load::<Cad, i64>(tx, 951_004, Cad).await.unwrap();
        assert_eq!(ord_951004.history().len(), 3);
        assert_eq!(ord_951004.balance(), OrderBalance::Settled);
        err
    })
    .await;
    assert!(matches!(
        ret_stale_cutoff,
        Err(Error::Pos(baskrel_pos::Error::Unauthorized))
    ));

    let abort_stale_cutoff = transaction(&mut db, async |tx| {
        let err = abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: 951,
                order_id: 951_005,
                currency: Cad,
                expected_order_revision: 1,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[CapturedRefundId {
                    capture_payment_id: 951_301,
                    refund_payment_id: 951_302,
                }],
                variance_ids: &[951_809],
                variance_reason: Some("Closed abort reason"),
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_110,
                },
                request_key: "abort-951005",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            Some(abort_paid_permit_with_cutoff(
                store,
                register_id,
                951,
                1,
                951_005,
                200,
                false,
                Some("Closed abort reason"),
                vec![(951_301, "cash".into(), 200, 200)],
                7,
            )),
        )
        .await;
        assert!(matches!(
            err,
            Err(Error::Pos(baskrel_pos::Error::Unauthorized))
        ));
        let abort_rcpt_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_pos.abort_receipts WHERE store_id = $1 AND request_key = 'abort-951005'",
        )
        .bind(store as i64)
        .fetch_one(&mut **tx)
        .await
        .unwrap();
        assert_eq!(abort_rcpt_count, 0);
        let stale_var_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_pos.post_close_variances WHERE store_id = $1 AND variance_id = 951809",
        )
        .bind(store as i64)
        .fetch_one(&mut **tx)
        .await
        .unwrap();
        assert_eq!(stale_var_count, 0);
        let ord_951005 = orders::load::<Cad, i64>(tx, 951_005, Cad).await.unwrap();
        assert_eq!(ord_951005.history().len(), 1);
        assert!(matches!(ord_951005.balance(), OrderBalance::Due(_)));
        err
    })
    .await;
    assert!(matches!(
        abort_stale_cutoff,
        Err(Error::Pos(baskrel_pos::Error::Unauthorized))
    ));

    let reclass_stale_cutoff = transaction(&mut db, async |tx| {
        let err = reclassify_tender(
            tx,
            &ReclassifyRequest {
                store,
                order_id: 951_004,
                reclassification: &TenderReclassification {
                    id: 951_901,
                    payment_id: 951_201,
                    from_tender_code: "cash".into(),
                    to_tender_code: "card".into(),
                    amount_minor: 300,
                    reason: "Post-close fix".into(),
                    actor: 7,
                    at_ms: t0 + 1_120,
                },
                catalog: &catalog,
                request_key: "rc-951004-1",
            },
            reclassify_permit(
                store,
                register_id,
                951,
                3,
                951_004,
                951_201,
                "cash",
                "card",
                300,
                7,
            ),
        )
        .await;
        assert!(matches!(
            err,
            Err(Error::Pos(baskrel_pos::Error::Unauthorized))
        ));
        let stale_var_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_pos.post_close_variances WHERE store_id = $1 AND variance_id IN (951807, 951808, 951809)",
        )
        .bind(store as i64)
        .fetch_one(&mut **tx)
        .await
        .unwrap();
        assert_eq!(stale_var_count, 0);
        let stale_rc_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_pos.tender_reclassifications WHERE store_id = $1 AND reclassification_id = 951901",
        )
        .bind(store as i64)
        .fetch_one(&mut **tx)
        .await
        .unwrap();
        assert_eq!(stale_rc_count, 0);
        err
    })
    .await;
    assert!(matches!(
        reclass_stale_cutoff,
        Err(Error::Pos(baskrel_pos::Error::Unauthorized))
    ));

    // 6. Important #5: reserved pos-auto-var: namespace rejected on standalone call,
    //    and fresh refund refuses to reuse a pre-existing standalone variance_id.
    let bad_ns_err = transaction(&mut db, async |tx| {
        record_post_close_variance(
            tx,
            &PostCloseVariance {
                id: 951_554,
                store,
                register_id,
                session_id: 951,
                order_id: None,
                tender_code: None,
                delta_minor: 10,
                reason: "Spoof namespace".into(),
                recorded_by: 7,
                at_ms: t0 + 1_150,
            },
            *b"CAD",
            None,
            None,
            "pos-auto-var:spoof",
            variance_permit(
                store,
                register_id,
                951,
                s1_closed.summary.revision,
                None,
                None,
                10,
                7,
            ),
        )
        .await
    })
    .await;
    assert!(matches!(bad_ns_err, Err(Error::Invalid)));

    transaction(&mut db, async |tx| {
        record_post_close_variance(
            tx,
            &PostCloseVariance {
                id: 951_555,
                store,
                register_id,
                session_id: 951,
                order_id: Some(951_004),
                tender_code: Some("cash".into()),
                delta_minor: -300,
                reason: "Standalone variance".into(),
                recorded_by: 7,
                at_ms: t0 + 1_160,
            },
            *b"CAD",
            Some(951_004),
            Some("cash"),
            "standalone-951555",
            variance_permit(
                store,
                register_id,
                951,
                s1_closed.summary.revision,
                Some(951_004),
                Some("cash"),
                -300,
                7,
            ),
        )
        .await
    })
    .await
    .unwrap();
    let reuse_var_err = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: 951,
                order_id: 951_004,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[951_220, 951_210],
                variance_ids: &[951_555, 951_808],
                variance_reason: Some("Split closed return"),
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_170,
                },
                request_key: "ret-951004-reuse",
            },
            &gift_cards,
            return_permit_with_cutoff(
                store,
                register_id,
                951,
                3,
                951_004,
                1,
                1_000,
                ReturnDisposition::Restock,
                600,
                true,
                Some("Split closed return"),
                vec![
                    (951_201, "cash".into(), 300, 300),
                    (951_202, "card".into(), 300, 0),
                ],
                7,
            ),
            |_l, _u| key_a,
        )
        .await
    })
    .await;
    assert!(matches!(reuse_var_err, Err(Error::Conflict)));

    // 7. Important #1 & #6: split refund [20, 10] + variance [7, 8] returns identical
    //    allocation order [7, 8] on fresh AND replay, and rejects changed variance_reason on replay.
    let split_fresh = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: 951,
                order_id: 951_004,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[951_220, 951_210],
                variance_ids: &[951_807, 951_808],
                variance_reason: Some("Split closed return"),
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_200,
                },
                request_key: "ret-951004-split",
            },
            &gift_cards,
            return_permit_with_cutoff(
                store,
                register_id,
                951,
                3,
                951_004,
                1,
                1_000,
                ReturnDisposition::Restock,
                600,
                true,
                Some("Split closed return"),
                vec![
                    (951_201, "cash".into(), 300, 300),
                    (951_202, "card".into(), 300, 0),
                ],
                7,
            ),
            |_l, _u| key_a,
        )
        .await
    })
    .await
    .unwrap();
    let fresh_var_ids: Vec<u64> = split_fresh
        .post_close_variances
        .iter()
        .map(|v| v.id)
        .collect();
    assert_eq!(fresh_var_ids, vec![951_807, 951_808]);

    let split_replay = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: 951,
                order_id: 951_004,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[951_220, 951_210],
                variance_ids: &[951_807, 951_808],
                variance_reason: Some("Split closed return"),
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_200,
                },
                request_key: "ret-951004-split",
            },
            &gift_cards,
            return_permit_with_cutoff(
                store,
                register_id,
                951,
                3,
                951_004,
                1,
                1_000,
                ReturnDisposition::Restock,
                600,
                true,
                Some("Split closed return"),
                vec![
                    (951_201, "cash".into(), 300, 300),
                    (951_202, "card".into(), 300, 0),
                ],
                7,
            ),
            |_l, _u| key_a,
        )
        .await
    })
    .await
    .unwrap();
    let replay_var_ids: Vec<u64> = split_replay
        .post_close_variances
        .iter()
        .map(|v| v.id)
        .collect();
    assert_eq!(replay_var_ids, vec![951_807, 951_808]);
    assert_eq!(
        split_replay.post_close_variances,
        split_fresh.post_close_variances
    );

    let ret_diff_reason = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: 951,
                order_id: 951_004,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 3,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[951_220, 951_210],
                variance_ids: &[951_807, 951_808],
                variance_reason: Some("Tampered reason"),
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_200,
                },
                request_key: "ret-951004-split",
            },
            &gift_cards,
            return_permit_with_cutoff(
                store,
                register_id,
                951,
                3,
                951_004,
                1,
                1_000,
                ReturnDisposition::Restock,
                600,
                true,
                Some("Tampered reason"),
                vec![
                    (951_201, "cash".into(), 300, 300),
                    (951_202, "card".into(), 300, 0),
                ],
                7,
            ),
            |_l, _u| key_a,
        )
        .await
    })
    .await;
    assert!(matches!(ret_diff_reason, Err(Error::Conflict)));

    // Closed-session paid abort replay rejects different variance_reason.
    transaction(&mut db, async |tx| {
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: 951,
                order_id: 951_005,
                currency: Cad,
                expected_order_revision: 1,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[CapturedRefundId {
                    capture_payment_id: 951_301,
                    refund_payment_id: 951_302,
                }],
                variance_ids: &[951_809],
                variance_reason: Some("Closed abort reason"),
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_250,
                },
                request_key: "abort-951005",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            Some(abort_paid_permit_with_cutoff(
                store,
                register_id,
                951,
                1,
                951_005,
                200,
                true,
                Some("Closed abort reason"),
                vec![(951_301, "cash".into(), 200, 200)],
                7,
            )),
        )
        .await
    })
    .await
    .unwrap();
    let abort_diff_reason = transaction(&mut db, async |tx| {
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: 951,
                order_id: 951_005,
                currency: Cad,
                expected_order_revision: 1,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[CapturedRefundId {
                    capture_payment_id: 951_301,
                    refund_payment_id: 951_302,
                }],
                variance_ids: &[951_809],
                variance_reason: Some("Tampered abort reason"),
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_250,
                },
                request_key: "abort-951005",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            Some(abort_paid_permit_with_cutoff(
                store,
                register_id,
                951,
                1,
                951_005,
                200,
                true,
                Some("Tampered abort reason"),
                vec![(951_301, "cash".into(), 200, 200)],
                7,
            )),
        )
        .await
    })
    .await;
    assert!(matches!(abort_diff_reason, Err(Error::Conflict)));

    // 8. Critical #4: starting with has_post_close_variance == true:
    //    (a) offsetting +100/-100 variances invalidate Review::fingerprint();
    //    (b) appending a second post-close reclassification invalidates Review::fingerprint()!
    let prep_with_var = transaction(&mut db, async |tx| {
        prepare_z_close(
            tx,
            &PrepareZCloseRequest {
                store,
                register_id,
                session_id: 951,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                document: b"Z951".to_vec(),
            },
        )
        .await
    })
    .await
    .unwrap();
    assert!(prep_with_var.summary.has_post_close_variance);
    transaction(&mut db, async |tx| {
        for (vid, delta, key_s) in [
            (951_850_u64, 100_i64, "v951-plus"),
            (951_851, -100, "v951-minus"),
        ] {
            record_post_close_variance(
                tx,
                &PostCloseVariance {
                    id: vid,
                    store,
                    register_id,
                    session_id: 951,
                    order_id: None,
                    tender_code: None,
                    delta_minor: delta,
                    reason: "Offsetting post-flag".into(),
                    recorded_by: 7,
                    at_ms: t0 + 1_300,
                },
                *b"CAD",
                None,
                None,
                key_s,
                variance_permit(
                    store,
                    register_id,
                    951,
                    s1_closed.summary.revision,
                    None,
                    None,
                    delta,
                    7,
                ),
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let stale_after_offset = transaction(&mut db, async |tx| {
        archive_z_close(
            tx,
            &ArchiveZCloseRequest {
                store,
                register_id,
                session_id: 951,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                actor: 7,
                now_ms: t0 + 2_000,
                document: b"Z951".to_vec(),
                expected_fingerprint: prep_with_var.fingerprint,
            },
        )
        .await
    })
    .await;
    assert!(matches!(stale_after_offset, Err(Error::Report(_))));

    // Now add first post-close reclassification, re-prepare (has_post_close_variance already true),
    // append second post-close reclassification -> fingerprint MUST change!
    transaction(&mut db, async |tx| {
        reclassify_tender(
            tx,
            &ReclassifyRequest {
                store,
                order_id: 951_004,
                reclassification: &TenderReclassification {
                    id: 951_911,
                    payment_id: 951_201,
                    from_tender_code: "cash".into(),
                    to_tender_code: "card".into(),
                    amount_minor: 100,
                    reason: "First post-close reclass".into(),
                    actor: 7,
                    at_ms: t0 + 1_400,
                },
                catalog: &catalog,
                request_key: "rc-951004-post-1",
            },
            reclassify_permit_with_cutoff(
                store,
                register_id,
                951,
                6,
                951_004,
                951_201,
                "cash",
                "card",
                100,
                true,
                7,
            ),
        )
        .await
    })
    .await
    .unwrap();
    let prep_with_rc1 = transaction(&mut db, async |tx| {
        prepare_z_close(
            tx,
            &PrepareZCloseRequest {
                store,
                register_id,
                session_id: 951,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                document: b"Z951".to_vec(),
            },
        )
        .await
    })
    .await
    .unwrap();
    assert!(prep_with_rc1.summary.has_post_close_variance);
    transaction(&mut db, async |tx| {
        reclassify_tender(
            tx,
            &ReclassifyRequest {
                store,
                order_id: 951_004,
                reclassification: &TenderReclassification {
                    id: 951_912,
                    payment_id: 951_201,
                    from_tender_code: "cash".into(),
                    to_tender_code: "card".into(),
                    amount_minor: 100,
                    reason: "Second post-close reclass".into(),
                    actor: 7,
                    at_ms: t0 + 1_450,
                },
                catalog: &catalog,
                request_key: "rc-951004-post-2",
            },
            reclassify_permit_with_cutoff(
                store,
                register_id,
                951,
                6,
                951_004,
                951_201,
                "cash",
                "card",
                100,
                true,
                7,
            ),
        )
        .await
    })
    .await
    .unwrap();
    let stale_after_rc2 = transaction(&mut db, async |tx| {
        archive_z_close(
            tx,
            &ArchiveZCloseRequest {
                store,
                register_id,
                session_id: 951,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                actor: 7,
                now_ms: t0 + 2_000,
                document: b"Z951".to_vec(),
                expected_fingerprint: prep_with_rc1.fingerprint,
            },
        )
        .await
    })
    .await;
    assert!(matches!(stale_after_rc2, Err(Error::Report(_))));

    // 9. Minor: separate refund session (distinct from sale session 951) closed before retry.
    let s_ref = transaction(&mut db, async |tx| {
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 952,
                config: &cfg,
                actor: 7,
                at_ms: t0 + 3_000,
                local_day: "2026-03-22",
                opening_float_minor: Some(2_000),
                request_key: "s952-open",
            },
        )
        .await
    })
    .await
    .unwrap();
    transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s_ref.id(),
                order_id: 951_006,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 2,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[951_402],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 30,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_100,
                },
                request_key: "ret-951006-sep",
            },
            &gift_cards,
            return_permit_with_cutoff(
                store,
                register_id,
                s_ref.id(),
                2,
                951_006,
                1,
                1_000,
                ReturnDisposition::Restock,
                400,
                false,
                None,
                vec![(951_401, "cash".into(), 400, 400)],
                7,
            ),
            |_l, _u| key_a,
        )
        .await
    })
    .await
    .unwrap();
    let s_ref_now = transaction(&mut db, async |tx| load_session(tx, store, 952).await)
        .await
        .unwrap();
    transaction(&mut db, async |tx| {
        close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id: 952,
                expected_revision: s_ref_now.revision(),
                actor: 7,
                at_ms: t0 + 4_000,
                closed_local_day: "2026-03-22",
                counted_cash_minor: Some(s_ref_now.expected_cash_minor().unwrap()),
                closing_note: None,
            },
        )
        .await
    })
    .await
    .unwrap();
    // Replay against closed refund session with original post_close: false permit succeeds!
    let sep_replay = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: 952,
                order_id: 951_006,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 2,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[951_402],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 30,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_100,
                },
                request_key: "ret-951006-sep",
            },
            &gift_cards,
            return_permit_with_cutoff(
                store,
                register_id,
                952,
                2,
                951_006,
                1,
                1_000,
                ReturnDisposition::Restock,
                400,
                false,
                None,
                vec![(951_401, "cash".into(), 400, 400)],
                7,
            ),
            |_l, _u| key_a,
        )
        .await
    })
    .await
    .unwrap();
    assert!(sep_replay.replayed);
    // Replay with tampered post_close: true permit rejected!
    let sep_bad_cutoff = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: 952,
                order_id: 951_006,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 2,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[951_402],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 30,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_100,
                },
                request_key: "ret-951006-sep",
            },
            &gift_cards,
            return_permit_with_cutoff(
                store,
                register_id,
                952,
                2,
                951_006,
                1,
                1_000,
                ReturnDisposition::Restock,
                400,
                true,
                None,
                vec![(951_401, "cash".into(), 400, 400)],
                7,
            ),
            |_l, _u| key_a,
        )
        .await
    })
    .await;
    assert!(matches!(
        sep_bad_cutoff,
        Err(Error::Pos(baskrel_pos::Error::Unauthorized))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn fix_pass_4_regressions() {
    use sha2::{Digest, Sha256};

    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = connect_all().await;
    let store = 1012;
    let register_id = 1;
    let register_id_2 = 2;
    let location = 1;
    let var_a = 71_001_i64;
    let var_b = 71_002_i64;
    let key_a = StockKey {
        location,
        variant: var_a,
    };
    let key_b = StockKey {
        location,
        variant: var_b,
    };
    let cfg = register_cfg(store, register_id);
    let cfg_2 = register_cfg(store, register_id_2);
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let t0 = 1_775_000_000_000_i64;
    let stock_exp = db_now_ms(&mut db).await + 900_000;

    let (s1, s2) = transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[
                Quantity::from_thousandths(50_000, key_a),
                Quantity::from_thousandths(50_000, key_b),
            ],
        )
        .await
        .unwrap();
        register_device(tx, &cfg).await?;
        register_device(tx, &cfg_2).await?;
        let s1 = open_session(
            tx,
            &OpenSessionRequest {
                session_id: 401,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-04-01",
                opening_float_minor: Some(5_000),
                request_key: "s401-open",
            },
        )
        .await?;
        let s2 = open_session(
            tx,
            &OpenSessionRequest {
                session_id: 402,
                config: &cfg_2,
                actor: 7,
                at_ms: t0,
                local_day: "2026-04-01",
                opening_float_minor: Some(5_000),
                request_key: "s402-open",
            },
        )
        .await?;
        Ok::<_, Error>((s1, s2))
    })
    .await
    .unwrap();

    // 1. Unequal-price item-limited coupon permutation test:
    //    basket [A=$1, B=$100] with 10% coupon item_limit=1 yields $0.10 on A (NOT $10 on B).
    let mut b_perm = CounterBasket::new(401_001, store, register_id).unwrap();
    b_perm
        .add_line(catalog_line(1, var_a as u64, 100, 1))
        .unwrap();
    b_perm
        .add_line(catalog_line(2, var_b as u64, 10_000, 1))
        .unwrap();
    b_perm.set_coupon(401).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b_perm, None).await)
        .await
        .unwrap();

    let mut rule_lim = Rule::new(401, Cad, Benefit::Percent(1_000));
    rule_lim.item_limit = Some(1);
    coupons.register_rule(store, &rule_lim, 1, true);
    let sale_ms = t0 + 100;
    let ctx_lim = Context {
        now: sale_ms.div_euclid(1_000),
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(10_100, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let cart_ba = [
        baskrel_cart::Line {
            id: 2,
            kind: baskrel_cart::Kind::Product {
                unit_price: Money::from_minor(10_000, Cad).per(1_i64),
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                eligible: true,
            },
            treatment: Treatment::Exempt,
        },
        baskrel_cart::Line {
            id: 1,
            kind: baskrel_cart::Kind::Product {
                unit_price: Money::from_minor(100, Cad).per(1_i64),
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                eligible: true,
            },
            treatment: Treatment::Exempt,
        },
    ];
    let meta_ba = [
        LineMetadata {
            line_id: 2,
            sku: Some(format!("SKU-{var_b}")),
            label: Some(format!("Item {var_b}")),
            description: format!("Item {var_b}"),
        },
        LineMetadata {
            line_id: 1,
            sku: Some(format!("SKU-{var_a}")),
            label: Some(format!("Item {var_a}")),
            description: format!("Item {var_a}"),
        },
    ];
    let sl_ab = [
        StockLine {
            line_id: 1,
            stock: Quantity::from_thousandths(1_000, key_a),
        },
        StockLine {
            line_id: 2,
            stock: Quantity::from_thousandths(1_000, key_b),
        },
    ];
    let build_ord_ba = |red_b: i64, red_a: i64, at_ms: i64| {
        let reds = [
            (2_u64, ExactAmount::from(Money::from_minor(red_b, Cad))),
            (1_u64, ExactAmount::from(Money::from_minor(red_a, Cad))),
        ];
        let q = baskrel_cart::quote(
            &cart_ba,
            baskrel_cart::Promotion::PerLine {
                reductions: &reds,
                settled: Some(Money::from_minor(red_b + red_a, Cad)),
            },
            RoundAt::Line,
        )
        .unwrap();
        Order::new(q, Stamp { actor: 7, at_ms }).unwrap()
    };
    let ord_bad_perm = build_ord_ba(1_000, 0, sale_ms);
    let bad_perm_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(401_001),
                expected_basket_revision: Some(b_perm.revision()),
                order_id: 401_001,
                order_number: None,
                order: &ord_bad_perm,
                line_metadata: &meta_ba,
                channel: "pos",
                stock_lines: &sl_ab,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 401,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_lim, &ctx_lim)),
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 9_100,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 401_101,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: sale_ms,
                },
                request_key: "sale-401001-bad-perm",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(bad_perm_err, Err(Error::Conflict)));

    // 2. Context mismatches (roles, spend, now) all reject on the guest basket.
    let ord_good_perm = build_ord_ba(0, 10, sale_ms);
    let bad_roles_ctx = Context {
        roles: Some(&["vip"]),
        ..ctx_lim
    };
    let bad_spend_high_ctx = Context {
        spend: ExactAmount::from(Money::from_minor(10_200, Cad)),
        ..ctx_lim
    };
    let bad_spend_low_ctx = Context {
        spend: ExactAmount::from(Money::from_minor(100, Cad)),
        ..ctx_lim
    };
    let bad_now_ctx = Context {
        now: sale_ms.div_euclid(1_000) - 1,
        ..ctx_lim
    };
    for (label, bad_ctx) in [
        ("sale-401001-bad-role", &bad_roles_ctx),
        ("sale-401001-bad-spend-hi", &bad_spend_high_ctx),
        ("sale-401001-bad-spend-lo", &bad_spend_low_ctx),
        ("sale-401001-bad-now", &bad_now_ctx),
    ] {
        let err = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id: s1.id(),
                    basket_id: Some(401_001),
                    expected_basket_revision: Some(b_perm.revision()),
                    order_id: 401_001,
                    order_number: None,
                    order: &ord_good_perm,
                    line_metadata: &meta_ba,
                    channel: "pos",
                    stock_lines: &sl_ab,
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: Some(CouponCommitSpec {
                        coupon_id: 401,
                        customer_id: None,
                        expected_rule_revision: Some(1),
                    }),
                    coupon_rule: Some((&rule_lim, bad_ctx)),
                    tier_purchase: None,
                    entries: &[TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 10_090,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 401_101,
                    }],
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: sale_ms,
                    },
                    request_key: label,
                },
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await
        })
        .await;
        assert!(
            matches!(err, Err(Error::Conflict)),
            "{label}: expected Conflict, got {err:?}"
        );
    }

    // Valid [B, A] order with $0.10 discount on A (and matching guest context) succeeds!
    let ok_perm = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(401_001),
                expected_basket_revision: Some(b_perm.revision()),
                order_id: 401_001,
                order_number: None,
                order: &ord_good_perm,
                line_metadata: &meta_ba,
                channel: "pos",
                stock_lines: &sl_ab,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 401,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_lim, &ctx_lim)),
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 10_090,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 401_101,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: sale_ms,
                },
                request_key: "sale-401001-ok-perm",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(ok_perm.state, SaleState::Completed);

    // Customer basket with roles Some(["member"]) rejects None, Some([]), and Some(["vip"]),
    // and succeeds with matching Some(["member"]).
    let mut b_role = CounterBasket::new(401_002, store, register_id).unwrap();
    b_role
        .add_line(catalog_line(1, var_a as u64, 1_000, 1))
        .unwrap();
    b_role
        .set_customer(Some(77), Some(vec!["member".into()]))
        .unwrap();
    b_role.set_coupon(402).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b_role, None).await)
        .await
        .unwrap();
    let rule_role = Rule::new(402, Cad, Benefit::Percent(1_000));
    coupons.register_rule(store, &rule_role, 1, true);
    let role_ms = t0 + 2_000;
    let ctx_role_ok = Context {
        now: role_ms.div_euclid(1_000),
        roles: Some(&["member"]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(1_000, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let q_role = quote_basket::<Cad, i64>(
        &b_role,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&rule_role, &ctx_role_ok)),
    )
    .unwrap();
    let meta_role = metadata_from_quote(&q_role.line_metadata);
    let ord_role = Order::new(
        q_role.cart_quote,
        Stamp {
            actor: 7,
            at_ms: role_ms,
        },
    )
    .unwrap();
    for (label, supplied_roles) in [
        ("sale-401002-role-none", None),
        ("sale-401002-role-empty", Some(&[][..])),
        ("sale-401002-role-wrong", Some(&["vip"][..])),
    ] {
        let bad_ctx = Context {
            roles: supplied_roles,
            ..ctx_role_ok
        };
        let err = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id: s1.id(),
                    basket_id: Some(401_002),
                    expected_basket_revision: Some(b_role.revision()),
                    order_id: 401_002,
                    order_number: None,
                    order: &ord_role,
                    line_metadata: &meta_role,
                    channel: "pos",
                    stock_lines: &[StockLine {
                        line_id: 1,
                        stock: Quantity::from_thousandths(1_000, key_a),
                    }],
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: Some(CouponCommitSpec {
                        coupon_id: 402,
                        customer_id: Some(77),
                        expected_rule_revision: Some(1),
                    }),
                    coupon_rule: Some((&rule_role, &bad_ctx)),
                    tier_purchase: None,
                    entries: &[TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 900,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 401_102,
                    }],
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: role_ms,
                    },
                    request_key: label,
                },
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await
        })
        .await;
        assert!(
            matches!(err, Err(Error::Conflict)),
            "{label}: expected Conflict, got {err:?}"
        );
    }
    let ok_role = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: Some(401_002),
                expected_basket_revision: Some(b_role.revision()),
                order_id: 401_002,
                order_number: None,
                order: &ord_role,
                line_metadata: &meta_role,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 402,
                    customer_id: Some(77),
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule_role, &ctx_role_ok)),
                tier_purchase: None,
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 900,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 401_102,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: role_ms,
                },
                request_key: "sale-401002-role-ok",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(ok_role.state, SaleState::Completed);

    // Identified customer (customer_id = Some(77), customer_roles = None) with an
    // exclusion-only coupon rejects ctx.roles = Some(&[]) (empty-role fallback is guest-only)
    // and rejects ctx.roles = None via Rule::quote.
    let mut b_excl = CounterBasket::new(401_003, store, register_id).unwrap();
    b_excl
        .add_line(catalog_line(1, var_a as u64, 1_000, 1))
        .unwrap();
    b_excl.set_customer(Some(77), None).unwrap();
    b_excl.set_coupon(403).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b_excl, None).await)
        .await
        .unwrap();
    let mut rule_excl = Rule::new(403, Cad, Benefit::Percent(1_000));
    rule_excl.excluded_roles = vec!["blocked".into()];
    let excl_ms = t0 + 2_500;
    let ctx_excl_guest = Context {
        now: excl_ms.div_euclid(1_000),
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(1_000, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let q_excl = quote_basket::<Cad, i64>(
        &b_excl,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&rule_excl, &ctx_excl_guest)),
    )
    .unwrap();
    let meta_excl = metadata_from_quote(&q_excl.line_metadata);
    let ord_excl = Order::new(
        q_excl.cart_quote,
        Stamp {
            actor: 7,
            at_ms: excl_ms,
        },
    )
    .unwrap();
    for (label, supplied_roles) in [
        ("sale-401003-excl-empty-roles", Some(&[][..])),
        ("sale-401003-excl-none-roles", None),
    ] {
        let bad_ctx = Context {
            roles: supplied_roles,
            ..ctx_excl_guest
        };
        let err = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id: s1.id(),
                    basket_id: Some(401_003),
                    expected_basket_revision: Some(b_excl.revision()),
                    order_id: 401_003,
                    order_number: None,
                    order: &ord_excl,
                    line_metadata: &meta_excl,
                    channel: "pos",
                    stock_lines: &[StockLine {
                        line_id: 1,
                        stock: Quantity::from_thousandths(1_000, key_a),
                    }],
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: Some(CouponCommitSpec {
                        coupon_id: 403,
                        customer_id: Some(77),
                        expected_rule_revision: Some(1),
                    }),
                    coupon_rule: Some((&rule_excl, &bad_ctx)),
                    tier_purchase: None,
                    entries: &[TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 900,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 401_103,
                    }],
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: excl_ms,
                    },
                    request_key: label,
                },
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await
        })
        .await;
        assert!(
            matches!(err, Err(Error::Conflict)),
            "{label}: expected Conflict, got {err:?}"
        );
    }

    // 3. Concurrent multi-item returns on the same session (orders contain A and B;
    //    order 1 returns B while order 2 returns A) succeed without deadlock.
    let make_two_line_ord = |price_a: i64, price_b: i64, at_ms: i64| {
        let mut b = CounterBasket::new(1, store, register_id).unwrap();
        b.add_line(catalog_line(1, var_a as u64, price_a, 1))
            .unwrap();
        b.add_line(catalog_line(2, var_b as u64, price_b, 1))
            .unwrap();
        let q = quote_basket::<Cad, i64>(&b, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
        let meta = metadata_from_quote(&q.line_metadata);
        (
            Order::new(q.cart_quote, Stamp { actor: 7, at_ms }).unwrap(),
            meta,
        )
    };
    let mut c1 = PgConnection::connect(&url).await.unwrap();
    let mut c2 = PgConnection::connect(&url).await.unwrap();
    for round in 0_i64..3 {
        let oid_1 = 401_100 + round * 2;
        let oid_2 = oid_1 + 1;
        let pid_1 = (401_200 + round * 2) as u64;
        let pid_2 = pid_1 + 1;
        let rid_1 = (401_300 + round * 2) as u64;
        let rid_2 = rid_1 + 1;
        let (ord_1, meta_1) = make_two_line_ord(200, 300, t0 + 5_000 + round * 10);
        let (ord_2, meta_2) = make_two_line_ord(200, 300, t0 + 5_005 + round * 10);
        let sale_k1 = format!("sale-ret-pair-{round}-1");
        let sale_k2 = format!("sale-ret-pair-{round}-2");
        transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id: s1.id(),
                    basket_id: None,
                    expected_basket_revision: None,
                    order_id: oid_1,
                    order_number: None,
                    order: &ord_1,
                    line_metadata: &meta_1,
                    channel: "pos",
                    stock_lines: &sl_ab,
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: None,
                    entries: &[TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 500,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: pid_1,
                    }],
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: t0 + 5_000 + round * 10,
                    },
                    request_key: &sale_k1,
                },
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await?;
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id: s1.id(),
                    basket_id: None,
                    expected_basket_revision: None,
                    order_id: oid_2,
                    order_number: None,
                    order: &ord_2,
                    line_metadata: &meta_2,
                    channel: "pos",
                    stock_lines: &sl_ab,
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: None,
                    entries: &[TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 500,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: pid_2,
                    }],
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp: Stamp {
                        actor: 7,
                        at_ms: t0 + 5_005 + round * 10,
                    },
                    request_key: &sale_k2,
                },
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await
        })
        .await
        .unwrap();

        let cat1 = catalog.clone();
        let cat2 = catalog.clone();
        let gc1 = gift_cards.clone();
        let gc2 = gift_cards.clone();
        let rk1 = format!("ret-pair-{round}-b");
        let rk2 = format!("ret-pair-{round}-a");
        let (r1, r2) = tokio::join!(
            async {
                transaction(&mut c1, async |tx| {
                    return_pos_line(
                        tx,
                        &PosReturnRequest {
                            store,
                            session_id: s1.id(),
                            order_id: oid_1,
                            currency: Cad,
                            line_id: 2,
                            quantity: Quantity::from_thousandths(1_000, 1_i64),
                            disposition: ReturnDisposition::Restock,
                            expected_order_revision: 2,
                            expected_stock_revision: 0,
                            catalog: &cat1,
                            refund_payment_ids: &[rid_1],
                            variance_ids: &[],
                            variance_reason: None,
                            base_command_id: 10,
                            stamp: Stamp {
                                actor: 7,
                                at_ms: t0 + 6_000 + round * 10,
                            },
                            request_key: &rk1,
                        },
                        &gc1,
                        return_permit(
                            store,
                            register_id,
                            s1.id(),
                            2,
                            oid_1 as u64,
                            2,
                            1_000,
                            ReturnDisposition::Restock,
                            300,
                            vec![(pid_1, "cash".into(), 300, 300)],
                            7,
                        ),
                        |lid, _u| if lid == 1 { key_a } else { key_b },
                    )
                    .await
                })
                .await
            },
            async {
                transaction(&mut c2, async |tx| {
                    return_pos_line(
                        tx,
                        &PosReturnRequest {
                            store,
                            session_id: s1.id(),
                            order_id: oid_2,
                            currency: Cad,
                            line_id: 1,
                            quantity: Quantity::from_thousandths(1_000, 1_i64),
                            disposition: ReturnDisposition::Restock,
                            expected_order_revision: 2,
                            expected_stock_revision: 0,
                            catalog: &cat2,
                            refund_payment_ids: &[rid_2],
                            variance_ids: &[],
                            variance_reason: None,
                            base_command_id: 10,
                            stamp: Stamp {
                                actor: 7,
                                at_ms: t0 + 6_005 + round * 10,
                            },
                            request_key: &rk2,
                        },
                        &gc2,
                        return_permit(
                            store,
                            register_id,
                            s1.id(),
                            2,
                            oid_2 as u64,
                            1,
                            1_000,
                            ReturnDisposition::Restock,
                            200,
                            vec![(pid_2, "cash".into(), 200, 200)],
                            7,
                        ),
                        |lid, _u| if lid == 1 { key_a } else { key_b },
                    )
                    .await
                })
                .await
            }
        );
        r1.expect("concurrent return B should succeed without deadlock");
        r2.expect("concurrent return A should succeed without deadlock");
    }

    // 4. Mixed partial-sale (gift_card 10 + cash 20) vs split-refund ([10, 20])
    //    concurrent collisions for both return_pos_line and abort_partial_sale.
    let gc_1: [u8; 32] = Sha256::digest(b"gc-fix4-1").into();
    let gc_2: [u8; 32] = Sha256::digest(b"gc-fix4-2").into();
    FakeGiftCards::seed(&mut db, 401_001, store, gc_1, 1_000).await;
    FakeGiftCards::seed(&mut db, 401_002, store, gc_2, 1_000).await;
    let make_single_ord = |reg: u64, var: i64, price: i64, at_ms: i64| {
        let mut b = CounterBasket::new(1, store, reg).unwrap();
        b.add_line(catalog_line(1, var as u64, price, 1)).unwrap();
        let q = quote_basket::<Cad, i64>(&b, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None)
            .unwrap();
        let meta = metadata_from_quote(&q.line_metadata);
        (
            Order::new(q.cart_quote, Stamp { actor: 7, at_ms }).unwrap(),
            meta,
        )
    };
    let assert_collision_not_deadlock = |err: &Error, label: &str| {
        let is_collision = matches!(
            err,
            Error::Conflict
                | Error::Order(baskrel_orders_postgres::Error::Payment(
                    baskrel_payments_postgres::Error::Conflict
                ))
        ) || matches!(
            err,
            Error::Order(baskrel_orders_postgres::Error::Payment(
                baskrel_payments_postgres::Error::Database(db_err)
            )) if db_err
                .as_database_error()
                .and_then(|d| d.code())
                .as_deref()
                == Some("23505")
        ) || matches!(
            err,
            Error::Database(db_err)
                if db_err
                    .as_database_error()
                    .and_then(|d| d.code())
                    .as_deref()
                    == Some("23505")
        );
        assert!(
            is_collision,
            "{label}: expected Conflict or 23505 (no deadlock 40P01), got {err:?}"
        );
    };

    // 4a. return_pos_line split refund [401_910, 401_920] vs partial sale (gc 401_910 + cash 401_920).
    let (ord_ret_src, meta_ret_src) = make_single_ord(register_id, var_a, 500, t0 + 7_000);
    let (ord_part_1, meta_part_1) = make_single_ord(register_id_2, var_b, 500, t0 + 7_010);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 401_020,
                order_number: None,
                order: &ord_ret_src,
                line_metadata: &meta_ret_src,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[
                    TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 200,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 401_401,
                    },
                    TenderSplitEntry {
                        tender_code: "card".into(),
                        amount_minor: 300,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 401_402,
                    },
                ],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 7_000,
                },
                request_key: "sale-401020-ret-src",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    let (r_ret_mix, r_sale_mix) = tokio::join!(
        async {
            transaction(&mut c1, async |tx| {
                return_pos_line(
                    tx,
                    &PosReturnRequest {
                        store,
                        session_id: s1.id(),
                        order_id: 401_020,
                        currency: Cad,
                        line_id: 1,
                        quantity: Quantity::from_thousandths(1_000, 1_i64),
                        disposition: ReturnDisposition::Restock,
                        expected_order_revision: 3,
                        expected_stock_revision: 0,
                        catalog: &catalog,
                        refund_payment_ids: &[401_910, 401_920],
                        variance_ids: &[],
                        variance_reason: None,
                        base_command_id: 10,
                        stamp: Stamp {
                            actor: 7,
                            at_ms: t0 + 7_100,
                        },
                        request_key: "ret-401020-mix",
                    },
                    &gift_cards,
                    return_permit(
                        store,
                        register_id,
                        s1.id(),
                        3,
                        401_020,
                        1,
                        1_000,
                        ReturnDisposition::Restock,
                        500,
                        vec![
                            (401_401, "cash".into(), 200, 200),
                            (401_402, "card".into(), 300, 0),
                        ],
                        7,
                    ),
                    |_l, _u| key_a,
                )
                .await
            })
            .await
        },
        async {
            transaction(&mut c2, async |tx| {
                commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: register_id_2,
                        session_id: s2.id(),
                        basket_id: None,
                        expected_basket_revision: None,
                        order_id: 401_022,
                        order_number: None,
                        order: &ord_part_1,
                        line_metadata: &meta_part_1,
                        channel: "pos",
                        stock_lines: &[StockLine {
                            line_id: 1,
                            stock: Quantity::from_thousandths(1_000, key_b),
                        }],
                        bundle_lines: &[],
                        stock_expires_ms: stock_exp,
                        shortfall_overrides: &[],
                        coupon: None,
                        coupon_rule: None,
                        tier_purchase: None,
                        entries: &[
                            TenderSplitEntry {
                                tender_code: "gift_card".into(),
                                amount_minor: 100,
                                external_ref: None,
                                gift_card_digest: Some(gc_1),
                                payment_id: 401_910,
                            },
                            TenderSplitEntry {
                                tender_code: "cash".into(),
                                amount_minor: 200,
                                external_ref: None,
                                gift_card_digest: None,
                                payment_id: 401_920,
                            },
                        ],
                        catalog: &catalog,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 1,
                        stamp: Stamp {
                            actor: 7,
                            at_ms: t0 + 7_100,
                        },
                        request_key: "sale-401022-mix",
                    },
                    &coupons,
                    &gift_cards,
                    &DenyAllBundles,
                    NO_PERMIT,
                )
                .await
            })
            .await
        }
    );
    assert_eq!(
        usize::from(r_ret_mix.is_ok()) + usize::from(r_sale_mix.is_ok()),
        1
    );
    let mix_err = r_ret_mix.err().or_else(|| r_sale_mix.err()).unwrap();
    assert_collision_not_deadlock(&mix_err, "return-vs-partial-sale");

    // 4b. abort_partial_sale split refund [401_930, 401_940] vs partial sale (gc 401_930 + cash 401_940).
    let (ord_abort_src, meta_abort_src) = make_single_ord(register_id, var_a, 500, t0 + 7_200);
    let (ord_part_2, meta_part_2) = make_single_ord(register_id_2, var_b, 500, t0 + 7_210);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 401_023,
                order_number: None,
                order: &ord_abort_src,
                line_metadata: &meta_abort_src,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[
                    TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 200,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 401_431,
                    },
                    TenderSplitEntry {
                        tender_code: "card".into(),
                        amount_minor: 100,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 401_432,
                    },
                ],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 7_200,
                },
                request_key: "sale-401023-abort-src",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    let (r_abort_mix, r_sale_mix2) = tokio::join!(
        async {
            transaction(&mut c1, async |tx| {
                abort_partial_sale::<Cad, i64, _, _, _>(
                    tx,
                    &AbortPartialRequest {
                        store,
                        session_id: s1.id(),
                        order_id: 401_023,
                        currency: Cad,
                        expected_order_revision: 2,
                        expected_stock_revision: 0,
                        reason: Reason::CustomerRequest,
                        refund_ids: &[
                            CapturedRefundId {
                                capture_payment_id: 401_431,
                                refund_payment_id: 401_930,
                            },
                            CapturedRefundId {
                                capture_payment_id: 401_432,
                                refund_payment_id: 401_940,
                            },
                        ],
                        variance_ids: &[],
                        variance_reason: None,
                        base_command_id: 10,
                        stamp: Stamp {
                            actor: 7,
                            at_ms: t0 + 7_300,
                        },
                        request_key: "abort-401023-mix",
                        unit: PhantomData,
                    },
                    &coupons,
                    &gift_cards,
                    Some(abort_paid_permit(
                        store,
                        register_id,
                        s1.id(),
                        2,
                        401_023,
                        300,
                        vec![
                            (401_431, "cash".into(), 200, 200),
                            (401_432, "card".into(), 100, 0),
                        ],
                        7,
                    )),
                )
                .await
            })
            .await
        },
        async {
            transaction(&mut c2, async |tx| {
                commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: register_id_2,
                        session_id: s2.id(),
                        basket_id: None,
                        expected_basket_revision: None,
                        order_id: 401_024,
                        order_number: None,
                        order: &ord_part_2,
                        line_metadata: &meta_part_2,
                        channel: "pos",
                        stock_lines: &[StockLine {
                            line_id: 1,
                            stock: Quantity::from_thousandths(1_000, key_b),
                        }],
                        bundle_lines: &[],
                        stock_expires_ms: stock_exp,
                        shortfall_overrides: &[],
                        coupon: None,
                        coupon_rule: None,
                        tier_purchase: None,
                        entries: &[
                            TenderSplitEntry {
                                tender_code: "gift_card".into(),
                                amount_minor: 100,
                                external_ref: None,
                                gift_card_digest: Some(gc_2),
                                payment_id: 401_930,
                            },
                            TenderSplitEntry {
                                tender_code: "cash".into(),
                                amount_minor: 200,
                                external_ref: None,
                                gift_card_digest: None,
                                payment_id: 401_940,
                            },
                        ],
                        catalog: &catalog,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 1,
                        stamp: Stamp {
                            actor: 7,
                            at_ms: t0 + 7_300,
                        },
                        request_key: "sale-401024-mix",
                    },
                    &coupons,
                    &gift_cards,
                    &DenyAllBundles,
                    NO_PERMIT,
                )
                .await
            })
            .await
        }
    );
    assert_eq!(
        usize::from(r_abort_mix.is_ok()) + usize::from(r_sale_mix2.is_ok()),
        1
    );
    let mix_err2 = r_abort_mix.err().or_else(|| r_sale_mix2.err()).unwrap();
    assert_collision_not_deadlock(&mix_err2, "abort-vs-partial-sale");

    // 4c. Synchronized two-abort collision on held gift-card tenders:
    //     Tx A holds GC 401_950 + captured cash 401_451 (refunded with payment ID 401_960);
    //     Tx B holds GC 401_960 + captured cash 401_452 (refunded with payment ID 401_950).
    let gc_3: [u8; 32] = Sha256::digest(b"gc-fix5-3").into();
    let gc_4: [u8; 32] = Sha256::digest(b"gc-fix5-4").into();
    FakeGiftCards::seed(&mut db, 401_003, store, gc_3, 1_000).await;
    FakeGiftCards::seed(&mut db, 401_004, store, gc_4, 1_000).await;
    let (ord_abort_a, meta_abort_a) = make_single_ord(register_id, var_a, 500, t0 + 7_400);
    let (ord_abort_b, meta_abort_b) = make_single_ord(register_id_2, var_b, 500, t0 + 7_410);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 401_025,
                order_number: None,
                order: &ord_abort_a,
                line_metadata: &meta_abort_a,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[
                    TenderSplitEntry {
                        tender_code: "gift_card".into(),
                        amount_minor: 100,
                        external_ref: None,
                        gift_card_digest: Some(gc_3),
                        payment_id: 401_950,
                    },
                    TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 200,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 401_451,
                    },
                ],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 7_400,
                },
                request_key: "sale-401025-abort-gc-a",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await?;
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: register_id_2,
                session_id: s2.id(),
                basket_id: None,
                expected_basket_revision: None,
                order_id: 401_026,
                order_number: None,
                order: &ord_abort_b,
                line_metadata: &meta_abort_b,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_b),
                }],
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &[
                    TenderSplitEntry {
                        tender_code: "gift_card".into(),
                        amount_minor: 100,
                        external_ref: None,
                        gift_card_digest: Some(gc_4),
                        payment_id: 401_960,
                    },
                    TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 200,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 401_452,
                    },
                ],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 7_410,
                },
                request_key: "sale-401026-abort-gc-b",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    for round in 0..10_i64 {
        let rk_a = format!("abort-401025-gc-r{round}");
        let rk_b = format!("abort-401026-gc-r{round}");
        let (r_abort_a, r_abort_b) = tokio::join!(
            async {
                transaction(&mut c1, async |tx| {
                    abort_partial_sale::<Cad, i64, _, _, _>(
                        tx,
                        &AbortPartialRequest {
                            store,
                            session_id: s1.id(),
                            order_id: 401_025,
                            currency: Cad,
                            expected_order_revision: 1,
                            expected_stock_revision: 0,
                            reason: Reason::CustomerRequest,
                            refund_ids: &[CapturedRefundId {
                                capture_payment_id: 401_451,
                                refund_payment_id: 401_960,
                            }],
                            variance_ids: &[],
                            variance_reason: None,
                            base_command_id: 10,
                            stamp: Stamp {
                                actor: 7,
                                at_ms: t0 + 7_500 + round,
                            },
                            request_key: &rk_a,
                            unit: PhantomData,
                        },
                        &coupons,
                        &gift_cards,
                        Some(abort_paid_permit(
                            store,
                            register_id,
                            s1.id(),
                            1,
                            401_025,
                            200,
                            vec![(401_451, "cash".into(), 200, 200)],
                            7,
                        )),
                    )
                    .await
                })
                .await
            },
            async {
                transaction(&mut c2, async |tx| {
                    abort_partial_sale::<Cad, i64, _, _, _>(
                        tx,
                        &AbortPartialRequest {
                            store,
                            session_id: s2.id(),
                            order_id: 401_026,
                            currency: Cad,
                            expected_order_revision: 1,
                            expected_stock_revision: 0,
                            reason: Reason::CustomerRequest,
                            refund_ids: &[CapturedRefundId {
                                capture_payment_id: 401_452,
                                refund_payment_id: 401_950,
                            }],
                            variance_ids: &[],
                            variance_reason: None,
                            base_command_id: 10,
                            stamp: Stamp {
                                actor: 7,
                                at_ms: t0 + 7_500 + round,
                            },
                            request_key: &rk_b,
                            unit: PhantomData,
                        },
                        &coupons,
                        &gift_cards,
                        Some(abort_paid_permit(
                            store,
                            register_id_2,
                            s2.id(),
                            1,
                            401_026,
                            200,
                            vec![(401_452, "cash".into(), 200, 200)],
                            7,
                        )),
                    )
                    .await
                })
                .await
            }
        );
        let err_a = r_abort_a.expect_err("abort A refund ID 401_960 collides with B held GC");
        let err_b = r_abort_b.expect_err("abort B refund ID 401_950 collides with A held GC");
        assert_collision_not_deadlock(&err_a, "two-abort-gc-a");
        assert_collision_not_deadlock(&err_b, "two-abort-gc-b");
    }
}

fn shirt_basket(store: u64, basket_id: u64) -> CounterBasket {
    let mut basket = CounterBasket::new(basket_id, store, 1).unwrap();
    for (id, size) in [(7, "S"), (8, "M")] {
        let mut line = catalog_line(id, 4101, 1200, 1);
        if let BasketLineKind::Catalog {
            product_id, sku, ..
        } = &mut line.kind
        {
            *product_id = 41;
            *sku = "SHIRT".into();
        }
        basket
            .add_selected(
                line,
                baskrel_cart::selections::Selection {
                    product: 41,
                    revision: 1,
                    values: [
                        ("size".into(), size.into()),
                        ("colour".into(), "red".into()),
                    ]
                    .into(),
                },
            )
            .unwrap();
    }
    basket
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn parked_sizes_are_distinct() {
    let mut db = connect_all().await;
    let store = 194_100;
    let mut tx = db.begin().await.unwrap();
    register_device(&mut tx, &register_cfg(store, 1))
        .await
        .unwrap();
    let basket = shirt_basket(store, 1);
    save_basket(&mut tx, &basket, None).await.unwrap();
    park_basket(&mut tx, store, 1).await.unwrap();
    let mut resumed = resume_basket(&mut tx, store, 1).await.unwrap();
    assert_eq!(resumed.selection(7).unwrap().values["size"], "S");
    assert_eq!(resumed.selection(8).unwrap().values["size"], "M");
    let rev = resumed.revision();
    resumed.remove_line(7).unwrap();
    resumed.add_line(custom_line(7, 500, 1)).unwrap();
    save_basket(&mut tx, &resumed, Some(rev)).await.unwrap();
    assert_eq!(load_basket(&mut tx, store, 1).await.unwrap(), resumed);
    sqlx::query(
        "UPDATE baskrel_pos.basket_lines SET product_id=42 WHERE store_id=$1 AND line_id=8",
    )
    .bind(store as i64)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert!(matches!(
        load_basket(&mut tx, store, 1).await,
        Err(Error::Pos(baskrel_pos::Error::Invalid))
    ));
    tx.rollback().await.unwrap();
}

async fn counter_catalog(db: &mut PgConnection, store: u64) {
    use baskrel_catalog_postgres::*;
    migrate(db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    for (product_id, slug) in [(41, "shirt"), (4201, "plain")] {
        let product = ProductInput {
            product_id,
            slug: slug.into(),
            title: slug.into(),
            description: String::new(),
            short_description: String::new(),
            purchase_note: String::new(),
            status: ProductStatus::Published,
            tax_class: "std".into(),
        };
        upsert_product(&mut tx, store, &product, None, 7, 1000)
            .await
            .unwrap();
    }
    for (product_id, variant_id, sku) in [
        (41, 4101, "SHIRT"),
        (41, 4102, "SHIRT-RED-XL"),
        (4201, 4201, "SKU-4201"),
    ] {
        let variant = VariantInput {
            product_id,
            variant_id,
            sku: sku.into(),
            description: String::new(),
            currency: *b"CAD",
            regular_price_minor: 1200,
            sale_price_minor: None,
            shipping_class: "parcel".into(),
            selling_unit: "each".into(),
            step_thousandths: 1000,
            pieces_per_unit: 1,
            min_thousandths: 1000,
            max_thousandths: None,
            status: VariantStatus::Active,
        };
        upsert_variant(&mut tx, store, &variant, None, 7, 1000)
            .await
            .unwrap();
    }
    let choices = VariantChoices {
        product_id: 41,
        attributes: vec![
            Attribute {
                key: "size".into(),
                values: vec!["S".into(), "M".into(), "XL".into()],
                default: Some("S".into()),
                global: false,
            },
            Attribute {
                key: "colour".into(),
                values: vec!["red".into(), "blue".into()],
                default: None,
                global: false,
            },
        ],
        variants: vec![
            VariantChoice {
                variant_id: 4101,
                values: Default::default(),
            },
            VariantChoice {
                variant_id: 4102,
                values: [
                    ("size".into(), "XL".into()),
                    ("colour".into(), "red".into()),
                ]
                .into(),
            },
        ],
    };
    upsert_variant_choices(&mut tx, store, &choices, None, 7, 1000)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

// The host reviews new sales in the command transaction and retains the exact result for retries.
async fn review_counter(
    tx: &mut Transaction<'_, Postgres>,
    basket: &CounterBasket,
) -> orders::LineChoices {
    let mut lines = orders::LineChoices::new();
    let mut items = Vec::new();
    for line in basket.lines() {
        lines.insert(line.line_id, None);
        if let BasketLineKind::Catalog { variant_id, .. } = line.kind {
            items.push(baskrel_cart::selections::Item {
                id: line.line_id,
                variant: variant_id as i64,
                thousandths: i64::from(line.quantity_units) * 1000,
                selection: basket.selection(line.line_id).cloned(),
            });
        }
    }
    for checked in baskrel_catalog_postgres::review_items(tx, basket.store(), &items)
        .await
        .unwrap()
    {
        let line = basket
            .lines()
            .iter()
            .find(|l| l.line_id == checked.item.id)
            .unwrap();
        let BasketLineKind::Catalog {
            product_id,
            sku,
            unit_price_minor,
            tax_class,
            ..
        } = &line.kind
        else {
            unreachable!()
        };
        assert_eq!(*product_id as i64, checked.product.product_id);
        assert_eq!(sku, &checked.variant.sku);
        assert_eq!(tax_class, &checked.product.tax_class);
        assert_eq!(
            Money::from_minor(*unit_price_minor, *b"CAD"),
            checked.variant.effective_price().unwrap()
        );
        if let Some(selection) = checked.item.selection {
            let display = checked
                .keys
                .into_iter()
                .map(|key| (key.clone(), key.clone(), selection.values[&key].clone()))
                .collect();
            lines.insert(
                line.line_id,
                Some(orders::Purchase {
                    variant: checked.item.variant,
                    sku: checked.variant.sku,
                    selection,
                    display,
                }),
            );
        }
    }
    lines
}

fn check_shirt_report(order: &Order<Cad, i64>, original_gross: i64) {
    use baskrel_reports::{Cell, Column, Definition, Fact, Kind, Schema};
    let schema = Schema::new(
        "sales",
        vec![
            Column::new("quantity", "Quantity", Kind::Integer),
            Column::new("gross", "Gross", Kind::Cents),
        ],
    )
    .unwrap();
    let definition = Definition {
        dataset: "sales".into(),
        columns: vec!["quantity".into(), "gross".into()],
        group_by: vec![],
        labels: Default::default(),
        filters: Default::default(),
        sort: None,
        calculations: vec![],
    };
    let facts = order.original().lines.iter().map(|line| Fact {
        id: line.id.to_string(),
        cells: vec![
            Cell::Number(order.remaining(line.id).unwrap().thousandths / 1000),
            Cell::Number(line.assessment.gross.minor),
        ],
    });
    let table = schema.run(&definition, |_| true, facts).unwrap();
    assert_eq!(
        table.totals,
        [Cell::Number(2), Cell::Number(original_gross)]
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn counter_replay_cannot_swap_sizes() {
    use baskrel_pos_postgres::checkout::commit_selected_sale;
    let mut db = connect_all().await;
    let store = 194_101;
    accounts::migrate(&mut db).await.unwrap();
    transaction(&mut db, async |tx| {
        accounts::record_customer(tx, store, 123).await
    })
    .await
    .unwrap();
    enroll_counter_buyers(&mut db, store, &[123]).await;
    let mut cfg = register_cfg(store, 1);
    cfg.location_id = 194_101;
    let key = StockKey {
        location: cfg.location_id,
        variant: 4101,
    };
    let plain = StockKey {
        variant: 4201,
        ..key
    };
    let now = db_now_ms(&mut db).await;
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let cards = FakeGiftCards::default();
    counter_catalog(&mut db, store).await;
    let rule = Rule::new(42, Cad, Benefit::Percent(1000));
    coupons.register_rule(store, &rule, 1, true);
    let ctx = Context {
        now: (now + 1).div_euclid(1000),
        roles: Some(&["member"]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(2400, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let parked = transaction(&mut db, async |tx| {
        register_device(tx, &cfg).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id: 1,
                config: &cfg,
                actor: 7,
                at_ms: now,
                local_day: "2026-03-07",
                opening_float_minor: Some(0),
                request_key: "open-shirts",
            },
        )
        .await?;
        stock::load_opening(
            tx,
            &[
                Quantity::from_thousandths(10_000, key),
                Quantity::from_thousandths(1000, plain),
            ],
        )
        .await?;
        let mut basket = shirt_basket(store, 1);
        basket.set_customer(Some(123), Some(vec!["member".into()]))?;
        basket.set_coupon(42)?;
        save_basket(tx, &basket, None).await?;
        park_basket(tx, store, 1).await?;
        resume_basket(tx, store, 1).await
    })
    .await
    .unwrap();

    let mut mixed = Vec::new();
    for id in [2, 3, 4] {
        let mut basket = shirt_basket(store, id);
        basket.add_line(custom_line(9, 500, 1)).unwrap();
        if id == 2 {
            basket
                .set_customer(Some(123), Some(vec!["member".into()]))
                .unwrap();
            basket.set_coupon(42).unwrap();
        } else if id == 4 {
            basket
                .set_manual_override(ManualDiscountOverride {
                    target: DiscountTarget::Cart,
                    amount_minor: 200,
                    authorized_by: 7,
                    at_ms: now,
                    reason: "Private override note".into(),
                })
                .unwrap();
        }
        mixed.push(
            transaction(&mut db, async |tx| {
                save_basket(tx, &basket, None).await?;
                park_basket(tx, store, id).await?;
                resume_basket(tx, store, id).await
            })
            .await
            .unwrap(),
        );
    }
    let mut direct = shirt_basket(store, 1);
    direct.add_line(custom_line(9, 500, 1)).unwrap();
    direct
        .add_line(catalog_line(u64::MAX, 4201, 1200, 1))
        .unwrap();
    for (basket, basket_id, order_id, request_key) in [
        (&parked, Some(1), 194_101, "parked-shirts"),
        (&mixed[0], Some(2), 194_104, "discounted-mixed-shirts"),
        (&mixed[1], Some(3), 194_105, "mixed-shirts"),
        (&mixed[2], Some(4), 194_106, "overridden-mixed-shirts"),
        (&direct, None, 194_102, "direct-shirts"),
    ] {
        let coupon_rule = basket.coupon_id().map(|_| (&rule, &ctx));
        let quote = quote_basket::<Cad, i64>(
            basket,
            Cad,
            RoundAt::Line,
            |_| Ok(Treatment::Exempt),
            coupon_rule,
        )
        .unwrap();
        let stamp = Stamp {
            actor: 7,
            at_ms: now + 1,
        };
        let order = Order::new(quote.cart_quote, stamp).unwrap();
        let gross = order.totals().gross.minor;
        let entries = [TenderSplitEntry {
            tender_code: "cash".into(),
            amount_minor: gross,
            external_ref: None,
            gift_card_digest: None,
            payment_id: order_id as u64,
        }];
        let mut stock_lines = vec![
            StockLine {
                line_id: 7,
                stock: Quantity::from_thousandths(1000, key),
            },
            StockLine {
                line_id: 8,
                stock: Quantity::from_thousandths(1000, key),
            },
        ];
        if basket_id.is_none() {
            stock_lines.push(StockLine {
                line_id: u64::MAX,
                stock: Quantity::from_thousandths(1000, plain),
            });
        }
        let req = CommitSaleRequest {
            store,
            register_id: 1,
            session_id: 1,
            basket_id,
            expected_basket_revision: basket_id.map(|_| basket.revision()),
            order_id,
            order_number: None,
            order: &order,
            line_metadata: &metadata_from_quote(&quote.line_metadata),
            channel: "pos",
            stock_lines: &stock_lines,
            bundle_lines: &[],
            stock_expires_ms: now + 600_000,
            shortfall_overrides: &[],
            coupon: basket.coupon_id().map(|coupon_id| CouponCommitSpec {
                coupon_id,
                customer_id: Some(123),
                expected_rule_revision: Some(1),
            }),
            coupon_rule,
            tier_purchase: None,
            entries: &entries,
            catalog: &catalog,
            rounding: CashRoundingPolicy::Exact,
            base_command_id: 1,
            stamp,
            request_key,
        };
        let permit = || {
            basket.manual_override().map(|ov| {
                mint_permit(
                    store,
                    7,
                    PosCommand {
                        permission: PosPermission::ManualDiscountOverride,
                        store,
                        register_id: 1,
                        session_id: 1,
                        expected_revision: basket.revision(),
                        order_id: Some(order_id as u64),
                        amount_minor: Some(ov.amount_minor),
                        effect: Some(PosCommandEffect::ManualOverride {
                            target: ov.target,
                            amount_minor: ov.amount_minor,
                            currency: *b"CAD",
                        }),
                    },
                )
            })
        };
        let commit = async |db: &mut PgConnection,
                            request: &CommitSaleRequest<'_, Cad, i64>,
                            lines: &orders::LineChoices| {
            transaction(db, async |tx| {
                commit_selected_sale(
                    tx,
                    request,
                    lines,
                    &coupons,
                    &cards,
                    &DenyAllBundles,
                    permit(),
                )
                .await
            })
            .await
        };
        let legacy = async |db: &mut PgConnection| {
            transaction(db, async |tx| {
                commit_sale(tx, &req, &coupons, &cards, &DenyAllBundles, NO_PERMIT).await
            })
            .await
        };
        let mut tx = db.begin().await.unwrap();
        let reviewed = review_counter(&mut tx, basket).await;
        tx.rollback().await.unwrap();
        let mut swapped = reviewed.clone();
        swapped.insert(7, reviewed[&8].clone());
        swapped.insert(8, reviewed[&7].clone());
        if basket_id.is_some() {
            assert!(legacy(&mut db).await.is_err());
            assert!(matches!(
                commit(
                    &mut db,
                    &CommitSaleRequest {
                        expected_basket_revision: Some(2),
                        ..req
                    },
                    &reviewed
                )
                .await,
                Err(Error::Stale)
            ));
            assert!(commit(&mut db, &req, &swapped).await.is_err());
            let mut wrong = reviewed.clone();
            wrong
                .get_mut(&7)
                .unwrap()
                .as_mut()
                .unwrap()
                .selection
                .product = 42;
            assert!(commit(&mut db, &req, &wrong).await.is_err());
        } else {
            let mut fractional = order.original().clone();
            let baskrel_cart::Kind::Product { quantity, .. } = &mut fractional.lines[0].kind else {
                unreachable!()
            };
            quantity.thousandths = 500;
            let mut bad_stock = stock_lines.clone();
            bad_stock[0].stock.thousandths = 500;
            let half = CommitSaleRequest {
                order: &Order::new(fractional, stamp).unwrap(),
                stock_lines: &bad_stock,
                ..req
            };
            assert!(matches!(
                commit(&mut db, &half, &reviewed).await,
                Err(Error::Invalid)
            ));

            bad_stock[0].stock = Quantity::from_thousandths(1000, plain);
            assert!(matches!(
                commit(
                    &mut db,
                    &CommitSaleRequest {
                        stock_lines: &bad_stock,
                        ..req
                    },
                    &reviewed
                )
                .await,
                Err(Error::Invalid)
            ));
        }

        let receipt = transaction(&mut db, async |tx| {
            let current = review_counter(tx, basket).await;
            assert_eq!(current, reviewed);
            commit_selected_sale(
                tx,
                &req,
                &current,
                &coupons,
                &cards,
                &DenyAllBundles,
                permit(),
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(receipt.state, SaleState::Completed);
        assert_eq!(
            receipt.settlement.as_ref().unwrap().order_gross_minor,
            gross
        );
        assert_eq!(
            receipt.stock_state,
            Some(baskrel_inventory::State::Captured)
        );
        if req.coupon.is_some() {
            assert!(personal_sale(&mut db, store, 123, order_id).await.is_none());
        }
        let mut tx = db.begin().await.unwrap();
        let original_order = orders::load::<Cad, i64>(&mut tx, order_id, Cad)
            .await
            .unwrap();
        let history = orders::line_history(&mut tx, order_id, 0).await.unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].2.display[0].2, "S");
        assert_eq!(history[1].2.display[0].2, "M");
        assert_eq!(
            orders::load_line_metadata(&mut tx, order_id, 0)
                .await
                .unwrap(),
            req.line_metadata
        );
        if let Some(id) = basket_id {
            if id == 1 {
                assert_eq!(gross, 2160);
                check_shirt_report(&original_order, gross);
            } else {
                let evidence: Option<String> = sqlx::query_scalar("SELECT basket_terms::text FROM baskrel_pos.sales WHERE store_id=$1 AND order_id=$2")
                    .bind(store as i64).bind(order_id).fetch_one(&mut *tx).await.unwrap();
                if id != 3 {
                    let evidence = evidence.unwrap();
                    assert!(
                        !evidence.contains("4101"),
                        "duplicated the accepted variant"
                    );
                    for private in [
                        "Private override note",
                        "Gift wrap",
                        "Gift Wrap",
                        "WRAP",
                        "Item 4101",
                        "Product 4101",
                    ] {
                        assert!(
                            !evidence.contains(private),
                            "receipt text leaked into replay evidence"
                        );
                    }
                } else {
                    assert!(evidence.is_none());
                }
            }
            sqlx::query("DELETE FROM baskrel_pos.baskets WHERE store_id=$1 AND basket_id=$2")
                .bind(store as i64)
                .bind(id as i64)
                .execute(&mut *tx)
                .await
                .unwrap();
        } else {
            sqlx::query(
                "UPDATE baskrel_catalog.variants SET sku='RENAMED'
                         WHERE store=$1 AND variant_id=4101",
            )
            .bind(store as i64)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        assert!(legacy(&mut db).await.is_err());
        assert!(commit(&mut db, &req, &swapped).await.is_err());
        let mut changed_metadata = req.line_metadata.to_vec();
        changed_metadata[0].sku = Some("RENAMED".into());
        assert!(
            commit(
                &mut db,
                &CommitSaleRequest {
                    line_metadata: &changed_metadata,
                    ..req
                },
                &reviewed
            )
            .await
            .is_err()
        );
        if basket.manual_override().is_some() {
            let denied = transaction(&mut db, async |tx| {
                commit_selected_sale(
                    tx,
                    &req,
                    &reviewed,
                    &coupons,
                    &cards,
                    &DenyAllBundles,
                    NO_PERMIT,
                )
                .await
            })
            .await;
            assert!(matches!(
                denied,
                Err(Error::Pos(baskrel_pos::Error::Unauthorized))
            ));
        }
        let retry = commit(&mut db, &req, &reviewed).await.unwrap();
        assert!(retry.replayed && retry.order_replayed && retry.stock_replayed == Some(true));
        assert_eq!(retry.order_revision, receipt.order_revision);
        assert_eq!(retry.settlement, receipt.settlement);
        let retry_order = transaction(&mut db, async |tx| {
            orders::load::<Cad, i64>(tx, order_id, Cad).await
        })
        .await
        .unwrap();
        assert_eq!(retry_order.original(), original_order.original());
        assert_eq!(retry_order.totals(), original_order.totals());
        assert_eq!(retry_order.history().len(), original_order.history().len());
    }
    let mut tx = db.begin().await.unwrap();
    let components = orders::load_stock_components(&mut tx, 194_101, 0)
        .await
        .unwrap();
    let returned = return_pos_line(
        &mut tx,
        &PosReturnRequest {
            store,
            session_id: 1,
            order_id: 194_101,
            currency: Cad,
            line_id: 7,
            quantity: Quantity::from_thousandths(1000, 1_i64),
            disposition: ReturnDisposition::Restock,
            expected_order_revision: 2,
            expected_stock_revision: 0,
            catalog: &catalog,
            refund_payment_ids: &[194_103],
            variance_ids: &[],
            variance_reason: None,
            base_command_id: 10,
            stamp: Stamp {
                actor: 7,
                at_ms: now + 2,
            },
            request_key: "return-small",
        },
        &cards,
        return_permit(
            store,
            1,
            1,
            2,
            194_101,
            7,
            1000,
            ReturnDisposition::Restock,
            1080,
            vec![(194_101, "cash".into(), 1080, 1080)],
            7,
        ),
        |line_id, _| {
            let c = components.iter().find(|c| c.line_id == line_id).unwrap();
            StockKey {
                location: c.location_id,
                variant: c.variant_id,
            }
        },
    )
    .await
    .unwrap();
    let order = orders::load::<Cad, i64>(&mut tx, 194_101, Cad)
        .await
        .unwrap();
    let history = orders::line_history(&mut tx, 194_101, returned.order_revision)
        .await
        .unwrap();
    assert_eq!(history[0].2.sku, "SHIRT");
    let remaining: Vec<_> = history
        .iter()
        .filter(|(_, id, _)| order.remaining(*id).unwrap().thousandths > 0)
        .map(|(_, _, purchase)| &purchase.selection.values["size"])
        .collect();
    assert_eq!(remaining, ["M"]);
    assert_eq!(order.totals().gross.minor, 1080);
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn pos_sales_populate_order_read_model_and_enforce_order_number_replay() {
    let mut db = connect_all().await;
    let store = 990_001_u64;
    let buyers = counter_buyers(&mut db, store).await;
    enroll_counter_buyers(&mut db, store, &[777, 778]).await;
    let register_id = 990_001_u64;
    let location = 990_001_i64;
    let variant = 990_001_i64;
    let session_id = 990_001_u64;
    let cfg = RegisterConfig {
        store,
        register_id,
        location_id: location,
        code: "RM-REG-1".into(),
        label: "Read Model Register".into(),
        currency: *b"CAD",
    };
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let t0 = db_now_ms(&mut db).await;
    let stock_exp = t0 + 600_000;

    sqlx::query(
        "INSERT INTO baskrel_inventory.balances(location_id, variant_id, on_hand) VALUES ($1, $2, 10000)",
    )
    .bind(location)
    .bind(variant)
    .execute(&mut db)
    .await
    .unwrap();

    transaction(&mut db, async |tx| {
        register_device(tx, &cfg).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-12-30",
                opening_float_minor: None,
                request_key: "rm-open-1",
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // 1. Completed sale with customer_id=777, order_number="POS-9901", channel="pos"
    let mut b1 = CounterBasket::new(990_001, store, register_id).unwrap();
    b1.add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    b1.set_customer(Some(777), None).unwrap();
    let b1 = transaction(&mut db, async |tx| {
        save_basket(tx, &b1, None).await?;
        load_basket(tx, store, 990_001).await
    })
    .await
    .unwrap();
    let q1 =
        quote_basket::<Cad, i64>(&b1, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None).unwrap();
    let s1_stamp = Stamp {
        actor: 7,
        at_ms: t0 + 1_000,
    };
    let ord1 = Order::new(q1.cart_quote, s1_stamp).unwrap();
    let lm1 = metadata_from_quote(&q1.line_metadata);
    let sl1 = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, StockKey { location, variant }),
    }];
    let e1 = [TenderSplitEntry {
        tender_code: "cash".into(),
        amount_minor: 1_000,
        external_ref: None,
        gift_card_digest: None,
        payment_id: 990_101,
    }];

    let r1 = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id,
                basket_id: Some(990_001),
                expected_basket_revision: Some(b1.revision()),
                order_id: 990_001,
                order_number: Some("POS-9901"),
                order: &ord1,
                line_metadata: &lm1,
                channel: "pos",
                stock_lines: &sl1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &e1,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: s1_stamp,
                request_key: "rm-sale-1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(r1.state, SaleState::Completed);
    assert!(personal_sale(&mut db, store, 777, 990_001).await.is_none());

    // Exact replay with same order_number succeeds
    let r1_replay = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id,
                basket_id: Some(990_001),
                expected_basket_revision: Some(b1.revision()),
                order_id: 990_001,
                order_number: Some("POS-9901"),
                order: &ord1,
                line_metadata: &lm1,
                channel: "pos",
                stock_lines: &sl1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &e1,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: s1_stamp,
                request_key: "rm-sale-1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(r1_replay.replayed);

    // Replay with changed order_number must return Error::Order(orders::Error::Conflict)
    let mismatch = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id,
                basket_id: Some(990_001),
                expected_basket_revision: Some(b1.revision()),
                order_id: 990_001,
                order_number: Some("POS-9999"),
                order: &ord1,
                line_metadata: &lm1,
                channel: "pos",
                stock_lines: &sl1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &e1,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: s1_stamp,
                request_key: "rm-sale-1",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(
        mismatch,
        Err(Error::Order(orders::Error::Conflict))
    ));

    // 2. Open partial sale with order_number="POS-9902" -> visible as Open with balance due
    let mut b2 = CounterBasket::new(990_002, store, register_id).unwrap();
    b2.add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    b2.set_customer(Some(777), None).unwrap();
    let b2 = transaction(&mut db, async |tx| {
        save_basket(tx, &b2, None).await?;
        load_basket(tx, store, 990_002).await
    })
    .await
    .unwrap();
    let q2 =
        quote_basket::<Cad, i64>(&b2, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None).unwrap();
    let s2_stamp = Stamp {
        actor: 7,
        at_ms: t0 + 2_000,
    };
    let ord2 = Order::new(q2.cart_quote, s2_stamp).unwrap();
    let lm2 = metadata_from_quote(&q2.line_metadata);
    let e2 = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 400,
        external_ref: Some("TERM-RM-2".into()),
        gift_card_digest: None,
        payment_id: 990_201,
    }];
    let r2 = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id,
                basket_id: Some(990_002),
                expected_basket_revision: Some(b2.revision()),
                order_id: 990_002,
                order_number: Some("POS-9902"),
                order: &ord2,
                line_metadata: &lm2,
                channel: "pos",
                stock_lines: &sl1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &e2,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: s2_stamp,
                request_key: "rm-sale-2",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(r2.state, SaleState::OpenPartial);

    // Query through baskrel_orders_postgres read model
    let mut filter = orders::OrderFilter::for_store(store);
    filter.channel = Some("pos".into());
    filter.customer_id = Some(777);
    filter.order_number = Some(orders::OrderNumberQuery::Prefix("POS-99".into()));
    let page = transaction(&mut db, async |tx| orders::list_orders(tx, &filter).await)
        .await
        .unwrap();
    assert_eq!(
        page.items.iter().map(|i| i.order_id).collect::<Vec<_>>(),
        vec![990_002, 990_001]
    );
    assert_eq!(page.items[0].status, orders::OrderStatus::Open);
    assert_eq!(page.items[0].captured_minor, 400);
    assert_eq!(page.items[0].balance_minor, 600);
    assert_eq!(page.items[1].status, orders::OrderStatus::Completed);
    assert_eq!(page.items[1].captured_minor, 1_000);
    assert_eq!(page.items[1].balance_minor, 0);

    let by_num = transaction(&mut db, async |tx| {
        orders::get_order_summary_by_number(tx, store, "POS-9901").await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(by_num.order_id, 990_001);
    assert_eq!(by_num.customer_id, Some(777));
    assert_eq!(by_num.channel.as_deref(), Some("pos"));

    // Abort partial sale -> status flips to Cancelled, balance 0 (after refund)
    let abort_r = transaction(&mut db, async |tx| {
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id,
                order_id: 990_002,
                currency: Cad,
                expected_order_revision: 1,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[CapturedRefundId {
                    capture_payment_id: 990_201,
                    refund_payment_id: 990_202,
                }],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_000,
                },
                request_key: "rm-abort-2",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
            Some(abort_paid_permit(
                store,
                register_id,
                session_id,
                1,
                990_002,
                400,
                vec![(990_201, "card".into(), 400, 0)],
                7,
            )),
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(abort_r.state, SaleState::Aborted);

    let after_abort = transaction(&mut db, async |tx| {
        orders::get_order_summary(tx, store, 990_002).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(after_abort.status, orders::OrderStatus::Cancelled);
    assert_eq!(after_abort.captured_minor, 400);
    assert_eq!(after_abort.refunded_minor, 400);
    assert_eq!(after_abort.balance_minor, 0);

    // Return completed sale line -> refunded_minor updates, status stays Completed
    transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id,
                order_id: 990_001,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 2,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[990_102],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 4_000,
                },
                request_key: "rm-ret-1",
            },
            &gift_cards,
            return_permit(
                store,
                register_id,
                session_id,
                2,
                990_001,
                1,
                1_000,
                ReturnDisposition::Restock,
                1_000,
                vec![(990_101, "cash".into(), 1_000, 1_000)],
                7,
            ),
            |_, _| StockKey { location, variant },
        )
        .await
    })
    .await
    .unwrap();

    let after_ret = transaction(&mut db, async |tx| {
        orders::get_order_summary(tx, store, 990_001).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(after_ret.status, orders::OrderStatus::Completed);
    assert_eq!(after_ret.gross_minor, 0);
    assert_eq!(after_ret.captured_minor, 1_000);
    assert_eq!(after_ret.refunded_minor, 1_000);
    assert_eq!(after_ret.balance_minor, 0);

    // 3. Stale basket revision (e.g. customer edited concurrently) rolls back orders::accept
    let mut b3 = CounterBasket::new(990_003, store, register_id).unwrap();
    b3.add_line(catalog_line(1, variant as u64, 500, 1))
        .unwrap();
    b3.set_customer(Some(777), None).unwrap();
    let rev_before = transaction(&mut db, async |tx| save_basket(tx, &b3, None).await)
        .await
        .unwrap();
    b3.set_customer(Some(888), None).unwrap();
    transaction(&mut db, async |tx| {
        save_basket(tx, &b3, Some(rev_before)).await
    })
    .await
    .unwrap();
    let q3 =
        quote_basket::<Cad, i64>(&b3, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None).unwrap();
    let s3_stamp = Stamp {
        actor: 7,
        at_ms: t0 + 5_000,
    };
    let ord3 = Order::new(q3.cart_quote, s3_stamp).unwrap();
    let lm3 = metadata_from_quote(&q3.line_metadata);
    let e3 = [TenderSplitEntry {
        tender_code: "cash".into(),
        amount_minor: 500,
        external_ref: None,
        gift_card_digest: None,
        payment_id: 990_301,
    }];
    let stale_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id,
                basket_id: Some(990_003),
                expected_basket_revision: Some(rev_before),
                order_id: 990_003,
                order_number: Some("POS-9903"),
                order: &ord3,
                line_metadata: &lm3,
                channel: "pos",
                stock_lines: &sl1,
                bundle_lines: &[],
                stock_expires_ms: stock_exp,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &e3,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: s3_stamp,
                request_key: "rm-sale-3-stale",
            },
            &coupons,
            &gift_cards,
            &DenyAllBundles,
            NO_PERMIT,
        )
        .await
    })
    .await;
    assert!(matches!(stale_err, Err(Error::Stale)));
    assert!(
        transaction(&mut db, async |tx| {
            orders::get_order_summary(tx, store, 990_003).await
        })
        .await
        .unwrap()
        .is_none()
    );

    let sale = async |db: &mut PgConnection, actor: u64, index: usize, id: u64| {
        transaction(db, async |tx| {
            let mut entries = e3.clone();
            entries[0].payment_id = id + 300;
            let order = Order::new(
                ord3.original().clone(),
                Stamp {
                    actor,
                    at_ms: s3_stamp.at_ms,
                },
            )
            .unwrap();
            commit_customer_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id,
                    basket_id: None,
                    expected_basket_revision: None,
                    order_id: id as i64,
                    order_number: Some(&format!("POS-{id}")),
                    order: &order,
                    line_metadata: &lm3,
                    channel: "pos",
                    stock_lines: &sl1,
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: None,
                    entries: &entries,
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp: s3_stamp,
                    request_key: &format!("rm-sale-{id}"),
                },
                &orders::LineChoices::from([(1, None)]),
                &buyers[index],
                cashier(store, id, PosPermission::Checkout),
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await
        })
        .await
    };
    assert!(sale(&mut db, 8, 0, 990_004).await.is_err());
    assert_eq!(
        sale(&mut db, 7, 0, 990_004).await.unwrap().state,
        SaleState::Completed
    );
    assert!(sale(&mut db, 7, 0, 990_004).await.unwrap().replayed);
    assert!(sale(&mut db, 7, 1, 990_004).await.is_err());
    assert_eq!(
        personal_sale(&mut db, store, 777, 990_004)
            .await
            .unwrap()
            .gross_minor,
        500
    );
    assert!(personal_sale(&mut db, store, 778, 990_004).await.is_none());
    assert_counter_history(&mut db, store, 777, 990_004, variant).await;

    use baskrel_companies::{Agreement, Period, Permission, Standing};
    use baskrel_companies_postgres as companies;
    companies::migrate(&mut db).await.unwrap();
    let validity = Period {
        from_ms: 1,
        until_ms: None,
    };
    transaction(&mut db, async |tx| {
        companies::upsert_company(
            tx,
            store,
            companies::CompanyInput {
                company_id: 30,
                standing: Standing::Active,
                terms: Some(Agreement {
                    id: 10,
                    revision: 1,
                    validity,
                }),
            },
            None,
            7,
            1,
        )
        .await?;
        companies::bootstrap_initial_manager(
            tx,
            store,
            companies::BootstrapManagerInput {
                company_id: 30,
                membership_id: 44,
                buyer_person: 777,
                validity,
                permissions: vec![Permission::Buy],
            },
            7,
            3,
            1,
        )
        .await?;
        Ok::<_, companies::Error>(())
    })
    .await
    .unwrap();
    let mut work = CounterBasket::new(990_050, store, register_id).unwrap();
    work.add_line(catalog_line(1, variant as u64, 500, 1))
        .unwrap();
    work.set_customer(Some(777), None).unwrap();
    let rev = transaction(&mut db, async |tx| save_basket(tx, &work, None).await)
        .await
        .unwrap();
    let purchase = transaction(&mut db, async |tx| buyers[0].company(tx, store, 30).await)
        .await
        .unwrap();
    let company_sale = async |db: &mut PgConnection, index: usize| {
        transaction(db, async |tx| {
            let mut entries = e3.clone();
            entries[0].payment_id = 990_350;
            commit_customer_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id,
                    basket_id: Some(990_050),
                    expected_basket_revision: Some(rev),
                    order_id: 990_050,
                    order_number: Some("POS-990050"),
                    order: &ord3,
                    line_metadata: &lm3,
                    channel: "pos",
                    stock_lines: &sl1,
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: Some(&purchase),
                    entries: &entries,
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp: s3_stamp,
                    request_key: "rm-sale-990050",
                },
                &orders::LineChoices::from([(1, None)]),
                &buyers[index],
                cashier(store, 990_050, PosPermission::Checkout),
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                NO_PERMIT,
            )
            .await
        })
        .await
    };
    assert!(company_sale(&mut db, 1).await.is_err());
    assert_eq!(
        company_sale(&mut db, 0).await.unwrap().state,
        SaleState::Completed
    );
    assert!(company_sale(&mut db, 0).await.unwrap().replayed);
    assert!(personal_sale(&mut db, store, 777, 990_050).await.is_none());
    let context = orders::BuyerSession {
        store,
        account: 777,
        revision: 1,
    }
    .company(30, 44);
    assert_eq!(
        transaction(&mut db, async |tx| orders::buyer_order(
            tx,
            context,
            orders::PurchaseRef::Id(990_050)
        )
        .await)
        .await
        .unwrap()
        .unwrap()
        .gross_minor,
        500
    );
    transaction(&mut db, async |tx| {
        companies::revoke_membership(tx, store, 44, 1, 7, 2).await
    })
    .await
    .unwrap();
    assert!(company_sale(&mut db, 0).await.is_err());
    assert!(
        transaction(&mut db, async |tx| orders::buyer_order(
            tx,
            context,
            orders::PurchaseRef::Id(990_050)
        )
        .await)
        .await
        .is_err()
    );

    use baskrel_pos_postgres::receipts::{Choice, Request, preference, prepare};
    let both = Choice {
        print: true,
        email: true,
    };
    let permit = || cashier(store, 990_004, PosPermission::Checkout);
    let mut printer = vec![];
    let mut mail = vec![];
    let print = Choice {
        print: true,
        email: false,
    };
    let email = Choice {
        print: false,
        email: true,
    };
    let neither = Choice {
        print: false,
        email: false,
    };
    for (order_id, request, expected) in [
        (990_002, Request::Once(print, None), Error::NotFound),
        (990_001, Request::Remember(email), Error::Invalid),
        (990_004, Request::Saved(email), Error::Stale),
    ] {
        let result = transaction(&mut db, async |tx| {
            prepare(
                tx,
                cashier(store, order_id, PosPermission::Checkout),
                request,
            )
            .await
        })
        .await;
        assert_eq!(result.err().unwrap().to_string(), expected.to_string());
    }
    for (id, request) in [
        (990_004, Request::Remember(both)),
        (990_004, Request::Remember(neither)),
        (990_005, Request::Saved(both)),
        (
            990_006,
            Request::Once(print, Some("ignored@example.test".into())),
        ),
        (990_007, Request::Once(email, None)),
        (990_008, Request::Remember(neither)),
        (990_009, Request::Saved(neither)),
        // Commercial attribution alone must not supply a saved destination.
        (990_001, Request::Once(both, None)),
    ] {
        if id > 990_004 {
            sale(&mut db, 7, 0, id).await.unwrap();
        }
        if let Some(plan) = transaction(&mut db, async |tx| {
            prepare(tx, cashier(store, id, PosPermission::Checkout), request).await
        })
        .await
        .unwrap()
        {
            assert_eq!(plan.missing_email, id == 990_001);
            if plan.print {
                printer.push(plan.order_id);
            }
            if let Some(to) = plan.email {
                mail.push((plan.order_id, to));
            }
        }
    }
    assert_eq!(printer, [990_004, 990_005, 990_006, 990_001]);
    assert_eq!(
        mail,
        [990_004, 990_005, 990_007].map(|id| (id, "family@example.test".to_string()))
    );
    transaction(&mut db, async |tx| {
        assert_eq!(preference(tx, permit(), &buyers[0]).await?, Some(neither));
        assert_eq!(preference(tx, permit(), &buyers[1]).await?, None);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    use baskrel_privacy_postgres as privacy;
    let pool = sqlx::PgPool::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    privacy::migrate(&pool).await.unwrap();
    let now = db_now_ms(&mut db).await;
    let subject = privacy::PrivacySubject {
        account_id: Some(777),
        customer_id: None,
        email: None,
    };
    transaction(&mut db, async |tx| {
        privacy::save_retention_policy(
            tx,
            store,
            &privacy::RetentionPolicyInput {
                inactive_account_days: Some(1),
                order_pii_retention_days: 365,
                forms_retention_days: None,
                mail_retention_days: None,
                marketing_retention_days: None,
            },
            None,
            7,
            now,
        )
        .await?;
        let export = privacy::export_personal_data(tx, store, &subject).await?;
        assert!(!format!("{export:?}").contains("family@example.test"));
        let counter = export.counter.unwrap();
        assert_eq!(counter.display_name, "Alex");
        assert_eq!(counter.contact, "family@example.test");
        assert_eq!(counter.receipt_print, Some(false));
        assert_eq!(counter.receipt_email, Some(false));
        let report =
            privacy::erase_personal_data(tx, store, "erase-counter", &subject, 7, now).await?;
        assert_eq!(report.counter_entries_deleted, 1);
        assert!(
            privacy::erase_personal_data(tx, store, "erase-counter", &subject, 7, now)
                .await?
                .replayed
        );
        let export = privacy::export_personal_data(tx, store, &subject).await?;
        assert!(export.buyer_assignments.is_empty());
        assert!(export.counter.is_none());
        Ok::<_, privacy::Error>(())
    })
    .await
    .unwrap();
    assert!(sale(&mut db, 7, 0, 990_004).await.is_err());
    let lookup = async |db: &mut PgConnection| {
        transaction(db, async |tx| {
            lookup_customers(tx, permit(), Contact::Email("family@example.test")).await
        })
        .await
        .unwrap()
    };
    let remaining = lookup(&mut db).await;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].name(), "Robin");
    transaction(&mut db, async |tx| {
        privacy::enforce_retention(tx, store, 7, now + 172_800_000).await
    })
    .await
    .unwrap();
    assert!(lookup(&mut db).await.is_empty());
}
#[path = "grouped_counter/mod.rs"]
mod grouped_counter;
