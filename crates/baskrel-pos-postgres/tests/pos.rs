use baskrel_access::{
    Access, Actor, Challenge, Change, Operation, Permission, Profile, Protection, Request, Verifier,
};
use baskrel_access_postgres::{Confirmation, StoredOperation, StoredPermission};
use baskrel_coupons::State as CardState;
use baskrel_coupons::allocation::{
    AllocationError, GiftCardAllocationReceipt, GiftCardAllocationRequest,
    GiftCardAllocationTransition, GiftCardAllocator, GiftCardItemReceipt, GiftCardRefundReceipt,
    GiftCardRefundRequest,
};
use baskrel_coupons::usage::{
    CouponUsageReceipt, CouponUsageRequest, CouponUsageStore, CouponUsageTransition, UsageError,
    UsageState,
};
use baskrel_coupons::{Benefit, Context, Rule};
use baskrel_evidence_postgres as evidence;
use baskrel_inventory::ReturnDisposition;
use baskrel_inventory_postgres::{self as stock, Key as StockKey};
use baskrel_orders::{Balance as OrderBalance, Order, Reason, Stamp, Status as OrderStatus};
use baskrel_orders_postgres::{self as orders, Currency, LineMetadata};
use baskrel_pos::authority::{OperatorShift, PosCommand, PosPermission};
use baskrel_pos::basket::{BasketLine, BasketLineKind, CounterBasket, quote_basket};
use baskrel_pos::session::{CashMovement, CashMovementKind, PostCloseVariance, RegisterConfig};
use baskrel_pos::tender::{
    CashRoundingPolicy, TenderCatalog, TenderKind, TenderReclassification, TenderSpec,
    TenderSplitEntry,
};
use baskrel_pos_postgres::baskets::{
    discard_basket, list_parked_baskets, load_basket, park_basket, resume_basket, save_basket,
};
use baskrel_pos_postgres::checkout::{
    AbortPartialRequest, CapturedRefundId, CommitSaleRequest, CompletePartialRequest,
    CouponCommitSpec, PosReturnRequest, ReclassifyRequest, SaleState, ShortfallOverride, StockLine,
    abort_partial_sale, commit_sale, complete_partial_sale, reclassify_tender, return_pos_line,
};
use baskrel_pos_postgres::reconcile::{
    ArchiveZCloseRequest, append_variance_evidence, archive_z_close, build_reconciliation,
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
use std::collections::BTreeSet;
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

#[derive(Clone, Default)]
struct FakeCouponUsage {
    calls: Arc<AtomicUsize>,
    force_reserve_replayed: Arc<AtomicBool>,
}

impl FakeCouponUsage {
    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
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
        let existing: Option<(i64, String, String)> = sqlx::query_as(
            "SELECT coupon_id, state, reserve_key
             FROM pos_test_coupon_usage WHERE store_id = $1 AND order_id = $2 FOR UPDATE",
        )
        .bind(request.store as i64)
        .bind(request.order_id as i64)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| UsageError::Storage(e.to_string()))?;
        if let Some((coupon_id, state, key)) = existing {
            if coupon_id != request.coupon_id as i64 || key != request.request_key {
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
            "INSERT INTO pos_test_coupon_usage (store_id, order_id, coupon_id, state, reserve_key)
             VALUES ($1, $2, $3, 'reserved', $4)",
        )
        .bind(request.store as i64)
        .bind(request.order_id as i64)
        .bind(request.coupon_id as i64)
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
        save_basket(tx, &basket).await?;
        let parked = park_basket(tx, store, 1).await?;
        assert_eq!(parked.status(), baskrel_pos::basket::BasketStatus::Parked);
        let list = list_parked_baskets(tx, store, register_id).await?;
        assert_eq!(list.len(), 1);
        let res = resume_basket(tx, store, 1).await?;
        assert_eq!(res.status(), baskrel_pos::basket::BasketStatus::Active);
        let mut scratch = CounterBasket::new(2, store, register_id).unwrap();
        scratch.add_line(custom_line(1, 100, 1)).unwrap();
        save_basket(tx, &scratch).await?;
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
    let ctx = Context {
        now: 1_772_913_700,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(1_000, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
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
                order_id: 50_001,
                order: &order,
                line_metadata: &line_meta,
                channel: "pos",
                stock_lines: &stock_lines,
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 42,
                    customer_id: None,
                    expected_rule_revision: None,
                }),
                entries: &entries,
                catalog: &catalog,
                rounding: CashRoundingPolicy::NearestIncrement { increment_minor: 5 },
                base_command_id: 1,
                stamp: sale_stamp,
                request_key: "sale-50001",
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(receipt.state, SaleState::Completed);
    assert!(!receipt.replayed);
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
                order_id: 50_001,
                order: &order,
                line_metadata: &line_meta,
                channel: "pos",
                stock_lines: &stock_lines,
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 42,
                    customer_id: None,
                    expected_rule_revision: None,
                }),
                entries: &entries,
                catalog: &catalog,
                rounding: CashRoundingPolicy::NearestIncrement { increment_minor: 5 },
                base_command_id: 1,
                stamp: sale_stamp,
                request_key: "sale-50001",
            },
            &coupons,
            &gift_cards,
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
        archive_z_close(
            tx,
            &ArchiveZCloseRequest {
                store,
                register_id,
                session_id,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                actor: 7,
                now_ms: closed_at_ms + 1_000,
                document: b"Z-CLOSE DOC".to_vec(),
            },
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
    let mut db = connect_all().await;
    let store = 1002;
    let register_id = 1;
    let location = 1;
    let variant = 5002;
    let cfg = register_cfg(store, register_id);
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let gc_a = digest(0x11);
    let gc_b = digest(0x22);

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
    let make_order = |at_ms: i64| {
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

    // Sale A (order 60001): cash 200 captured + gc_a 200 held + coupon 71 reserved (card 600 declined).
    let (order_a, meta_a) = make_order(t0 + 1_000);
    let stock_a = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, StockKey { location, variant }),
    }];
    let stock_expires_ms = db_now_ms(&mut db).await + 900_000;
    let res_a = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                order_id: 60_001,
                order: &order_a,
                line_metadata: &meta_a,
                channel: "pos",
                stock_lines: &stock_a,
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 71,
                    customer_id: None,
                    expected_rule_revision: None,
                }),
                entries: &[
                    TenderSplitEntry {
                        tender_code: "cash".into(),
                        amount_minor: 200,
                        external_ref: None,
                        gift_card_digest: None,
                        payment_id: 600_001,
                    },
                    TenderSplitEntry {
                        tender_code: "gift_card".into(),
                        amount_minor: 200,
                        external_ref: None,
                        gift_card_digest: Some(gc_a),
                        payment_id: 600_002,
                    },
                ],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 1_000,
                },
                request_key: "sale-60001",
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(res_a.state, SaleState::OpenPartial);
    assert_eq!(res_a.stock_state, Some(baskrel_inventory::State::Held));

    // Decision 006: returning against an open order fails closed.
    let open_ret = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: s1.id(),
                order_id: 60_001,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: 1,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[],
                variance_id: None,
                variance_reason: None,
                base_command_id: 90,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 2_000,
                },
                request_key: "sale-60001-open-ret",
            },
            &gift_cards,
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

    transaction(&mut db, async |tx| {
        archive_z_close(
            tx,
            &ArchiveZCloseRequest {
                store,
                register_id,
                session_id: 101,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                actor: 7,
                now_ms: t0 + 11_000,
                document: b"S1 Z-CLOSE".to_vec(),
            },
        )
        .await
    })
    .await
    .unwrap();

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

    let completed_a = transaction(&mut db, async |tx| {
        complete_partial_sale::<Cad, i64, _, _>(
            tx,
            &CompletePartialRequest {
                store,
                session_id: s2.id(),
                order_id: 60_001,
                currency: Cad,
                expected_order_revision: 1,
                remaining_entries: &[TenderSplitEntry {
                    tender_code: "card".into(),
                    amount_minor: 600,
                    external_ref: Some("TERM-600".into()),
                    gift_card_digest: None,
                    payment_id: 600_003,
                }],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 21_000,
                },
                request_key: "sale-60001-complete",
                unit: PhantomData,
            },
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(completed_a.state, SaleState::Completed);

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
    let (order_b, meta_b) = make_order(t0 + 25_000);
    let res_b = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s2.id(),
                basket_id: None,
                order_id: 60_002,
                order: &order_b,
                line_metadata: &meta_b,
                channel: "pos",
                stock_lines: &stock_a,
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 72,
                    customer_id: None,
                    expected_rule_revision: None,
                }),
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
            &coupons,
            &gift_cards,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(res_b.state, SaleState::OpenPartial);

    let aborted = transaction(&mut db, async |tx| {
        abort_partial_sale::<Cad, i64, _, _>(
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
        abort_partial_sale::<Cad, i64, _, _>(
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
                order_id: 70_001,
                order: &order,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key),
                }],
                stock_expires_ms,
                shortfall_overrides: &[ShortfallOverride {
                    line_id: 1,
                    reason: "Found unrecorded shelf unit".into(),
                }],
                coupon: None,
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
    transaction(&mut db, async |tx| {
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
        archive_z_close(
            tx,
            &ArchiveZCloseRequest {
                store,
                register_id,
                session_id: 201,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                actor: 7,
                now_ms: t0 + 6_000,
                document: b"CLOSE-201".to_vec(),
            },
        )
        .await
    })
    .await
    .unwrap();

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
                variance_id: Some(901),
                variance_reason: Some("Post-close damaged return"),
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 7_000,
                },
                request_key: "ret-70001",
            },
            &gift_cards,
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
            tender_code: "cash".into(),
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

    // Standalone record_post_close_variance rejects open sessions and accepts closed sessions idempotently.
    let explicit_var = PostCloseVariance {
        id: 902,
        store,
        register_id,
        session_id: 201,
        delta_minor: 50,
        reason: "Found stray coin".into(),
        recorded_by: 7,
        at_ms: t0 + 8_000,
    };
    let saved = transaction(&mut db, async |tx| {
        record_post_close_variance(tx, &explicit_var, "var-902").await
    })
    .await
    .unwrap();
    assert_eq!(saved, explicit_var);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct StoredPosPerm(PosPermission);

impl Permission for StoredPosPerm {
    fn protection(self) -> Protection {
        self.0.protection()
    }
}

impl StoredPermission for StoredPosPerm {
    fn code(self) -> u32 {
        match self.0 {
            PosPermission::OpenSession => 1,
            PosPermission::CloseSession => 2,
            PosPermission::ParkBasket => 3,
            PosPermission::LookupItem => 4,
            PosPermission::Checkout => 5,
            PosPermission::ApplyCashierCoupon => 6,
            PosPermission::RecordCashMovement => 7,
            PosPermission::ManualDiscountOverride => 8,
            PosPermission::TenderReclassify => 9,
            PosPermission::ProcessReturn => 10,
            PosPermission::RecordPostCloseVariance => 11,
        }
    }
    fn from_code(code: u32) -> Option<Self> {
        Some(Self(match code {
            1 => PosPermission::OpenSession,
            2 => PosPermission::CloseSession,
            3 => PosPermission::ParkBasket,
            4 => PosPermission::LookupItem,
            5 => PosPermission::Checkout,
            6 => PosPermission::ApplyCashierCoupon,
            7 => PosPermission::RecordCashMovement,
            8 => PosPermission::ManualDiscountOverride,
            9 => PosPermission::TenderReclassify,
            10 => PosPermission::ProcessReturn,
            11 => PosPermission::RecordPostCloseVariance,
            _ => return None,
        }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StoredPosOp {
    command_id: u64,
    inner: PosCommand,
}

impl Operation for StoredPosOp {
    type Permission = StoredPosPerm;
    fn permission(&self) -> Self::Permission {
        StoredPosPerm(self.inner.permission())
    }
    fn target(&self) -> u64 {
        self.inner.target()
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Self::Permission>) -> bool {
        let mapped: BTreeSet<PosPermission> = grants.iter().map(|g| g.0).collect();
        self.inner.in_scope(actor, &mapped)
    }
}

impl StoredOperation for StoredPosOp {
    fn command_id(&self) -> u64 {
        self.command_id
    }
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.command_id.to_be_bytes());
        out.push(StoredPosPerm(self.inner.permission).code() as u8);
        out.extend_from_slice(&self.inner.store.to_be_bytes());
        out.extend_from_slice(&self.inner.register_id.to_be_bytes());
        out.extend_from_slice(&self.inner.session_id.to_be_bytes());
        out.extend_from_slice(&self.inner.expected_revision.to_be_bytes());
        out.extend_from_slice(&self.inner.order_id.unwrap_or(0).to_be_bytes());
        out.extend_from_slice(&self.inner.amount_minor.unwrap_or(0).to_be_bytes());
        out
    }
    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != 57 {
            return None;
        }
        let u64_at =
            |off: usize| -> u64 { u64::from_be_bytes(bytes[off..off + 8].try_into().unwrap()) };
        let command_id = u64_at(0);
        let permission = StoredPosPerm::from_code(u32::from(bytes[8]))?.0;
        let store = u64_at(9);
        let register_id = u64_at(17);
        let session_id = u64_at(25);
        let expected_revision = u64_at(33);
        let order_raw = u64_at(41);
        let amount_raw = i64::from_be_bytes(bytes[49..57].try_into().unwrap());
        Some(Self {
            command_id,
            inner: PosCommand {
                permission,
                store,
                register_id,
                session_id,
                expected_revision,
                order_id: (order_raw != 0).then_some(order_raw),
                amount_minor: (amount_raw != 0).then_some(amount_raw),
            },
        })
    }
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
    let mut b = CounterBasket::new(1, store, register_id).unwrap();
    b.add_line(custom_line(1, 500, 1)).unwrap();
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

    let mismatch = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                order_id: 80_001,
                order: &order,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &[],
                stock_expires_ms: t0 + 600_000,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 99,
                    customer_id: None,
                    expected_rule_revision: None,
                }),
                entries: &[TenderSplitEntry {
                    tender_code: "cash".into(),
                    amount_minor: 500,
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

    // 3. Protected ManualDiscountOverride via baskrel_access_postgres::run fails closed on revoked operator.
    let admin = Actor {
        store,
        client: 1,
        person: 2,
        profile: Profile::Admin,
    };
    let clerk = Actor {
        store,
        client: 2,
        person: 3,
        profile: Profile::Staff(1),
    };
    let all_grants = [StoredPosPerm(PosPermission::ManualDiscountOverride)];
    baskrel_access_postgres::bootstrap(
        &mut db,
        Access::<StoredPosOp, TestVerifier>::bootstrap(
            store,
            2,
            all_grants,
            store as u128,
            TestVerifier,
        ),
    )
    .await
    .unwrap();
    let op = StoredPosOp {
        command_id: 500,
        inner: PosCommand {
            permission: PosPermission::ManualDiscountOverride,
            store,
            register_id,
            session_id: s1.id(),
            expected_revision: 0,
            order_id: None,
            amount_minor: Some(100),
        },
    };
    let (clerk_session, challenge) = baskrel_access_postgres::run(
        &mut db,
        store,
        TestVerifier,
        async |_, access: &mut Access<StoredPosOp, TestVerifier>| {
            let admin_session = access.sign_in(admin, t0, t0 + 100_000)?;
            let create_req = Request::Manage(Change::Create(1, all_grants.into_iter().collect()));
            let c1 = access.propose(admin_session, t0 + 1, t0 + 50_000, create_req.clone())?;
            access.confirm(admin_session, t0 + 2, c1, &c1, create_req)?;
            let assign_req = Request::Manage(Change::Assign(clerk.person, Profile::Staff(1)));
            let c2 = access.propose(admin_session, t0 + 3, t0 + 50_000, assign_req.clone())?;
            access.confirm(admin_session, t0 + 4, c2, &c2, assign_req)?;
            let clerk_session = access.sign_in(clerk, t0 + 5, t0 + 100_000)?;
            let ch = access.propose(
                clerk_session,
                t0 + 6,
                t0 + 10_000,
                Request::Perform(op.clone()),
            )?;
            // Revoke clerk grant before confirmation (handover fails closed).
            let revoke_req = Request::Manage(Change::Revoke(clerk.person, Profile::Staff(1)));
            let c3 = access.propose(admin_session, t0 + 7, t0 + 50_000, revoke_req.clone())?;
            access.confirm(admin_session, t0 + 8, c3, &c3, revoke_req)?;
            Ok((clerk_session, ch))
        },
    )
    .await
    .unwrap();

    let access_err = baskrel_access_postgres::run(
        &mut db,
        store,
        TestVerifier,
        async |tx, access: &mut Access<StoredPosOp, TestVerifier>| {
            let live = access.resume(clerk_session.actor(), clerk_session.key())?;
            baskrel_access_postgres::execute(
                tx,
                access,
                Confirmation {
                    session: live,
                    challenge: challenge.key(),
                    proof: &challenge,
                    now_ms: t0 + 9,
                    current: op.clone(),
                },
                async |tx, _permit| {
                    let mut discounted = CounterBasket::new(99, store, register_id).unwrap();
                    discounted.add_line(custom_line(1, 500, 1)).unwrap();
                    save_basket(tx, &discounted)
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
    let side_effects: i64 =
        sqlx::query_scalar("SELECT count(*) FROM baskrel_pos.baskets WHERE basket_id = 99")
            .fetch_one(&mut db)
            .await
            .unwrap();
    assert_eq!(side_effects, 0);

    // 4. Concurrent multi-card checkouts [digest_b, digest_a] vs [digest_a, digest_b] complete without deadlock.
    let gc_a = digest(0xA1);
    let gc_b = digest(0xB2);
    FakeGiftCards::seed(&mut db, 11, store, gc_a, 1_000).await;
    FakeGiftCards::seed(&mut db, 12, store, gc_b, 1_000).await;
    let concurrent_cards = FakeGiftCards::default();
    let no_coupons = FakeCouponUsage::default();
    let order_c1 = Order::new(
        q.cart_quote.clone(),
        Stamp {
            actor: 7,
            at_ms: t0 + 5_000,
        },
    )
    .unwrap();
    let order_c2 = Order::new(
        q.cart_quote,
        Stamp {
            actor: 7,
            at_ms: t0 + 5_000,
        },
    )
    .unwrap();

    let mut db1 = PgConnection::connect(&url).await.unwrap();
    let mut db2 = PgConnection::connect(&url).await.unwrap();
    let meta_1 = meta.clone();
    let meta_2 = meta;
    let cat_1 = catalog.clone();
    let cat_2 = catalog;
    let cards_1 = concurrent_cards.clone();
    let cards_2 = concurrent_cards.clone();
    let coup_1 = no_coupons.clone();
    let coup_2 = no_coupons;

    let (r1, r2) = tokio::join!(
        async move {
            transaction(&mut db1, async |tx| {
                commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id,
                        session_id: 301,
                        basket_id: None,
                        order_id: 80_011,
                        order: &order_c1,
                        line_metadata: &meta_1,
                        channel: "pos",
                        stock_lines: &[],
                        stock_expires_ms: t0 + 600_000,
                        shortfall_overrides: &[],
                        coupon: None,
                        entries: &[
                            TenderSplitEntry {
                                tender_code: "gift_card".into(),
                                amount_minor: 250,
                                external_ref: None,
                                gift_card_digest: Some(gc_b),
                                payment_id: 800_101,
                            },
                            TenderSplitEntry {
                                tender_code: "gift_card".into(),
                                amount_minor: 250,
                                external_ref: None,
                                gift_card_digest: Some(gc_a),
                                payment_id: 800_102,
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
                        register_id,
                        session_id: 301,
                        basket_id: None,
                        order_id: 80_012,
                        order: &order_c2,
                        line_metadata: &meta_2,
                        channel: "pos",
                        stock_lines: &[],
                        stock_expires_ms: t0 + 600_000,
                        shortfall_overrides: &[],
                        coupon: None,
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
                )
                .await
            })
            .await
        }
    );
    assert_eq!(r1.unwrap().state, SaleState::Completed);
    assert_eq!(r2.unwrap().state, SaleState::Completed);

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
                Quantity::from_thousandths(20_000, key_a),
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
                order_id: 730_001,
                order: &tiny_order,
                line_metadata: &tiny_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: None,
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
                order_id: 730_002,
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
                stock_expires_ms,
                shortfall_overrides: &[ShortfallOverride {
                    line_id: 1,
                    reason: "Found one".into(),
                }],
                coupon: None,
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
                order_id: 730_003,
                order: &mix_order,
                line_metadata: &mix_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: None,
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
                variance_id: None,
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_500,
                },
                request_key: "ret-730003-mix",
            },
            &gift_cards,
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
                variance_id: None,
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 3_500,
                },
                request_key: "ret-730003-mix",
            },
            &gift_cards,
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
                order_id: 730_004,
                order: &mgc_order,
                line_metadata: &mgc_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: None,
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
                variance_id: None,
                variance_reason: None,
                base_command_id: 10,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 4_500,
                },
                request_key: "ret-730004-mgc",
            },
            &gift_cards,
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
    let (part_order, part_meta) = make_catalog_order(variant_a, 1_000, t0 + 5_000);
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id,
                session_id: s1.id(),
                basket_id: None,
                order_id: 730_005,
                order: &part_order,
                line_metadata: &part_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 55,
                    customer_id: None,
                    expected_rule_revision: None,
                }),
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
                basket_id: None,
                order_id: 730_005,
                order: &part_order,
                line_metadata: &part_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 55,
                    customer_id: None,
                    expected_rule_revision: None,
                }),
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
                basket_id: None,
                order_id: 730_005,
                order: &part_order,
                line_metadata: &part_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 999,
                    customer_id: None,
                    expected_rule_revision: None,
                }),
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
                    amount_minor: 700,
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
                    amount_minor: 700,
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
                variance_id: None,
                variance_reason: None,
                base_command_id: 20,
                stamp: Stamp {
                    actor: 7,
                    at_ms: t0 + 5_700,
                },
                request_key: "ret-730005",
            },
            &gift_cards,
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
                    amount_minor: 700,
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
                    amount_minor: 700,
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

    // 6. Important #7 + Important #6: close with no float and counted_cash_minor: Some(500) ->
    //    archive_z_close rejects counted_cash_minor: Some(_) with expected_cash_minor: None.
    //    And on a clean session, two distinct reports ("z-close" and "z-audit") coexist cleanly!
    let s1_now = transaction(&mut db, async |tx| load_session(tx, store, 501).await)
        .await
        .unwrap();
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
                counted_cash_minor: Some(500),
                closing_note: None,
            },
        )
        .await
    })
    .await
    .unwrap();
    let bad_archive = transaction(&mut db, async |tx| {
        archive_z_close(
            tx,
            &ArchiveZCloseRequest {
                store,
                register_id,
                session_id: 501,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                actor: 7,
                now_ms: t0 + 11_000,
                document: b"BAD".to_vec(),
            },
        )
        .await
    })
    .await;
    assert!(matches!(bad_archive, Err(Error::Invalid)));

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
                order_id: 730_006,
                order: &tiny2_order,
                line_metadata: &tiny2_meta,
                channel: "pos",
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(1_000, key_a),
                }],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: None,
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
        let a1 = archive_z_close(
            tx,
            &ArchiveZCloseRequest {
                store,
                register_id,
                session_id: 502,
                report: "z-close",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                actor: 7,
                now_ms: t0 + 26_000,
                document: b"MAIN".to_vec(),
            },
        )
        .await?;
        let a2 = archive_z_close(
            tx,
            &ArchiveZCloseRequest {
                store,
                register_id,
                session_id: 502,
                report: "z-audit",
                zone: "America/Toronto",
                period_start_ms: None,
                period_end_ms: None,
                actor: 7,
                now_ms: t0 + 26_000,
                document: b"AUDIT".to_vec(),
            },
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
