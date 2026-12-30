use crate::is_unique_violation;
use crate::rules::{RuleRow, count_active_usage_inner, load_rule_by_id};
use crate::tier_store::TierScheduleRow;
use baskrel_coupons::usage::{
    CouponUsageReceipt, CouponUsageRequest, CouponUsageStore, CouponUsageTransition,
    DiscountCandidateSnapshot, RuleSnapshot, UsageError, UsageState,
};
use serde::Deserialize;
use sqlx::{PgConnection, Postgres, Transaction};

const ORDER_LOCK_SEED: i64 = 741;

#[derive(Clone, Copy, Debug, Default)]
pub struct PgCouponUsageStore;

fn to_usage_i64(value: u64) -> Result<i64, UsageError> {
    if value == 0 {
        return Err(UsageError::Invalid);
    }
    i64::try_from(value).map_err(|_| UsageError::Invalid)
}

fn to_opt_usage_i64(value: Option<u64>) -> Result<Option<i64>, UsageError> {
    value.map(to_usage_i64).transpose()
}

fn to_usage_u64(value: i64) -> Result<u64, UsageError> {
    if value <= 0 {
        return Err(UsageError::Invalid);
    }
    u64::try_from(value).map_err(|_| UsageError::Invalid)
}

pub(crate) fn map_store_error(err: crate::Error) -> UsageError {
    match err {
        crate::Error::Conflict => UsageError::Conflict,
        crate::Error::Missing => UsageError::Missing,
        crate::Error::Usage(err) => err,
        crate::Error::Storage(err) => UsageError::Storage(err.to_string()),
        crate::Error::Invalid | crate::Error::Isolation | crate::Error::Coupon(_) => {
            UsageError::Invalid
        }
    }
}

fn storage_err(err: sqlx::Error) -> UsageError {
    UsageError::Storage(err.to_string())
}

fn parse_state(raw: &str) -> Result<UsageState, UsageError> {
    match raw {
        "reserved" => Ok(UsageState::Reserved),
        "committed" => Ok(UsageState::Committed),
        "released" => Ok(UsageState::Released),
        _ => Err(UsageError::Invalid),
    }
}

fn is_expired(expires_at_sec: Option<i64>, at_ms: i64) -> bool {
    expires_at_sec.is_some_and(|end| i128::from(at_ms) >= i128::from(end) * 1_000)
}

async fn lock_order(db: &mut PgConnection, store: i64, order_id: i64) -> Result<(), UsageError> {
    let lock_key = format!("{store}:{order_id}");
    let read_committed: bool = sqlx::query_scalar(
        "SELECT current_setting('transaction_isolation') = 'read committed'
         FROM pg_advisory_xact_lock(hashtextextended($1, $2))",
    )
    .bind(lock_key)
    .bind(ORDER_LOCK_SEED)
    .fetch_one(db)
    .await
    .map_err(storage_err)?;
    if !read_committed {
        return Err(UsageError::Invalid);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscountCandidatesDto {
    manual_rule: Option<RuleRow>,
    tier_schedules: Vec<TierScheduleRow>,
}

#[derive(sqlx::FromRow)]
struct UsageRow {
    coupon_id: i64,
    customer_id: Option<i64>,
    expected_rule_revision: Option<i64>,
    state: String,
    reserve_request_key: String,
    commit_request_key: Option<String>,
    release_request_key: Option<String>,
}

#[derive(sqlx::FromRow)]
struct LockedRule {
    active: bool,
    revision: i64,
    usage_limit: Option<i64>,
    per_customer_limit: Option<i64>,
    expires_at: Option<i64>,
}

async fn load_existing_usage(
    db: &mut PgConnection,
    store: i64,
    order_id: i64,
    for_update: bool,
) -> Result<Option<UsageRow>, UsageError> {
    let sql = if for_update {
        "SELECT coupon_id, customer_id, expected_rule_revision, state,
                reserve_request_key, commit_request_key, release_request_key
         FROM baskrel_coupons.usage_reservations
         WHERE store = $1 AND order_id = $2
         FOR UPDATE"
    } else {
        "SELECT coupon_id, customer_id, expected_rule_revision, state,
                reserve_request_key, commit_request_key, release_request_key
         FROM baskrel_coupons.usage_reservations
         WHERE store = $1 AND order_id = $2"
    };
    sqlx::query_as::<_, UsageRow>(sql)
        .bind(store)
        .bind(order_id)
        .fetch_optional(db)
        .await
        .map_err(storage_err)
}

async fn lock_rule(
    db: &mut PgConnection,
    store: i64,
    coupon_id: i64,
) -> Result<Option<LockedRule>, UsageError> {
    sqlx::query_as::<_, LockedRule>(
        "SELECT active, revision, usage_limit, per_customer_limit, expires_at
         FROM baskrel_coupons.rules
         WHERE store = $1 AND coupon_id = $2
         FOR UPDATE",
    )
    .bind(store)
    .bind(coupon_id)
    .fetch_optional(db)
    .await
    .map_err(storage_err)
}

async fn reserve_key_exists(
    db: &mut PgConnection,
    store: i64,
    request_key: &str,
) -> Result<bool, UsageError> {
    sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM baskrel_coupons.usage_reservations
             WHERE store = $1 AND reserve_request_key = $2
         )",
    )
    .bind(store)
    .bind(request_key)
    .fetch_one(db)
    .await
    .map_err(storage_err)
}

async fn transition_usage(
    tx: &mut Transaction<'_, Postgres>,
    transition: &CouponUsageTransition,
    target: UsageState,
) -> Result<CouponUsageReceipt, UsageError> {
    transition.validate()?;
    let store_i64 = to_usage_i64(transition.store)?;
    let order_i64 = to_usage_i64(transition.order_id)?;
    let coupon_i64 = to_usage_i64(transition.coupon_id)?;

    // Canonical lock order: advisory (store, order_id) -> rules FOR UPDATE -> usage_reservations FOR UPDATE.
    lock_order(tx, store_i64, order_i64).await?;

    let rule = lock_rule(tx, store_i64, coupon_i64).await?;
    if rule.is_none() {
        let existing = load_existing_usage(tx, store_i64, order_i64, false).await?;
        return Err(if existing.is_some() {
            UsageError::Conflict
        } else {
            UsageError::Missing
        });
    }

    let existing = load_existing_usage(tx, store_i64, order_i64, true)
        .await?
        .ok_or(UsageError::Missing)?;
    if existing.coupon_id != coupon_i64 {
        return Err(UsageError::Conflict);
    }

    let current = parse_state(&existing.state)?;
    let replayed = match (current, target) {
        (UsageState::Reserved, UsageState::Committed) => {
            sqlx::query(
                "UPDATE baskrel_coupons.usage_reservations
                 SET state = 'committed', commit_request_key = $3, committed_at_ms = $4
                 WHERE store = $1 AND order_id = $2 AND state = 'reserved'",
            )
            .bind(store_i64)
            .bind(order_i64)
            .bind(&transition.request_key)
            .bind(transition.at_ms)
            .execute(&mut **tx)
            .await
            .map_err(|err| {
                if is_unique_violation(&err) {
                    UsageError::Conflict
                } else {
                    storage_err(err)
                }
            })?;
            false
        }
        (UsageState::Reserved, UsageState::Released) => {
            sqlx::query(
                "UPDATE baskrel_coupons.usage_reservations
                 SET state = 'released', release_request_key = $3, released_at_ms = $4
                 WHERE store = $1 AND order_id = $2 AND state = 'reserved'",
            )
            .bind(store_i64)
            .bind(order_i64)
            .bind(&transition.request_key)
            .bind(transition.at_ms)
            .execute(&mut **tx)
            .await
            .map_err(|err| {
                if is_unique_violation(&err) {
                    UsageError::Conflict
                } else {
                    storage_err(err)
                }
            })?;
            false
        }
        (UsageState::Committed, UsageState::Committed)
            if existing.commit_request_key.as_deref() == Some(transition.request_key.as_str()) =>
        {
            true
        }
        (UsageState::Released, UsageState::Released)
            if existing.release_request_key.as_deref() == Some(transition.request_key.as_str()) =>
        {
            true
        }
        _ => return Err(UsageError::Conflict),
    };

    Ok(CouponUsageReceipt {
        coupon_id: transition.coupon_id,
        state: target,
        replayed,
    })
}

impl CouponUsageStore<Transaction<'_, Postgres>> for PgCouponUsageStore {
    async fn reserve_usage(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        request: &CouponUsageRequest,
    ) -> Result<CouponUsageReceipt, UsageError> {
        request.validate()?;
        let store_i64 = to_usage_i64(request.store)?;
        let order_i64 = to_usage_i64(request.order_id)?;
        let coupon_i64 = to_usage_i64(request.coupon_id)?;
        let customer_i64 = to_opt_usage_i64(request.customer_id)?;
        let expected_rev_i64 = to_opt_usage_i64(request.expected_rule_revision)?;

        // Canonical lock order: advisory (store, order_id) -> rules FOR UPDATE -> usage_reservations.
        lock_order(tx, store_i64, order_i64).await?;

        // Check replay for (store, order_id) first so exact retries succeed even after rule edits or expiry.
        if let Some(existing) = load_existing_usage(tx, store_i64, order_i64, false).await? {
            if existing.coupon_id == coupon_i64
                && existing.customer_id == customer_i64
                && existing.expected_rule_revision == expected_rev_i64
                && existing.reserve_request_key == request.request_key
            {
                return Ok(CouponUsageReceipt {
                    coupon_id: request.coupon_id,
                    state: parse_state(&existing.state)?,
                    replayed: true,
                });
            }
            return Err(UsageError::Conflict);
        }

        let Some(rule) = lock_rule(tx, store_i64, coupon_i64).await? else {
            return Err(
                if reserve_key_exists(tx, store_i64, &request.request_key).await? {
                    UsageError::Conflict
                } else {
                    UsageError::Missing
                },
            );
        };

        if reserve_key_exists(tx, store_i64, &request.request_key).await? {
            return Err(UsageError::Conflict);
        }
        if !rule.active {
            return Err(UsageError::Conflict);
        }
        if is_expired(rule.expires_at, request.at_ms) {
            return Err(UsageError::Expired);
        }
        if expected_rev_i64.is_some_and(|expected| expected != rule.revision) {
            return Err(UsageError::RuleChanged);
        }
        if rule.per_customer_limit.is_some() && customer_i64.is_none() {
            return Err(UsageError::CustomerRequired);
        }

        let (used, used_by_customer) =
            count_active_usage_inner(tx, store_i64, coupon_i64, customer_i64)
                .await
                .map_err(storage_err)?;
        let usage_limit = rule.usage_limit.map(to_usage_u64).transpose()?;
        let per_customer_limit = rule.per_customer_limit.map(to_usage_u64).transpose()?;
        if usage_limit.is_some_and(|max| used >= max)
            || per_customer_limit.is_some_and(|max| used_by_customer.is_none_or(|n| n >= max))
        {
            return Err(UsageError::UsageLimitExceeded);
        }

        sqlx::query(
            "INSERT INTO baskrel_coupons.usage_reservations
             (store, order_id, coupon_id, customer_id, expected_rule_revision,
              state, reserve_request_key, reserved_at_ms)
             VALUES ($1, $2, $3, $4, $5, 'reserved', $6, $7)",
        )
        .bind(store_i64)
        .bind(order_i64)
        .bind(coupon_i64)
        .bind(customer_i64)
        .bind(expected_rev_i64)
        .bind(&request.request_key)
        .bind(request.at_ms)
        .execute(&mut **tx)
        .await
        .map_err(|err| {
            if is_unique_violation(&err) {
                UsageError::Conflict
            } else {
                storage_err(err)
            }
        })?;

        Ok(CouponUsageReceipt {
            coupon_id: request.coupon_id,
            state: UsageState::Reserved,
            replayed: false,
        })
    }

    async fn commit_usage(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        transition: &CouponUsageTransition,
    ) -> Result<CouponUsageReceipt, UsageError> {
        transition_usage(tx, transition, UsageState::Committed).await
    }

    async fn release_usage(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        transition: &CouponUsageTransition,
    ) -> Result<CouponUsageReceipt, UsageError> {
        transition_usage(tx, transition, UsageState::Released).await
    }

    async fn load_usage(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        store: u64,
        order_id: u64,
    ) -> Result<Option<CouponUsageReceipt>, UsageError> {
        let store_i64 = to_usage_i64(store)?;
        let order_i64 = to_usage_i64(order_id)?;
        let row: Option<(i64, String)> = sqlx::query_as(
            "SELECT coupon_id, state
             FROM baskrel_coupons.usage_reservations
             WHERE store = $1 AND order_id = $2",
        )
        .bind(store_i64)
        .bind(order_i64)
        .fetch_optional(&mut **tx)
        .await
        .map_err(storage_err)?;
        match row {
            None => Ok(None),
            Some((coupon_id, state)) => Ok(Some(CouponUsageReceipt {
                coupon_id: to_usage_u64(coupon_id)?,
                state: parse_state(&state)?,
                replayed: false,
            })),
        }
    }

    async fn load_rule(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        store: u64,
        coupon_id: u64,
        currency: [u8; 3],
    ) -> Result<Option<RuleSnapshot<[u8; 3]>>, UsageError> {
        let _ = to_usage_i64(store)?;
        let _ = to_usage_i64(coupon_id)?;
        if !currency.iter().all(u8::is_ascii_uppercase) {
            return Err(UsageError::Invalid);
        }
        let stored = match load_rule_by_id(tx, store, coupon_id).await {
            Ok(Some(stored)) => stored,
            Ok(None) => return Ok(None),
            Err(err) => return Err(map_store_error(err)),
        };
        if stored.rule.currency != currency {
            return Err(UsageError::Conflict);
        }
        Ok(Some(RuleSnapshot {
            rule: stored.rule,
            revision: stored.revision,
            active: stored.active,
        }))
    }

    async fn load_discount_candidates(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        store: u64,
        manual_coupon_id: Option<u64>,
        company_id: Option<u64>,
        currency: [u8; 3],
    ) -> Result<DiscountCandidateSnapshot, UsageError> {
        let store_i64 = to_usage_i64(store)?;
        let coupon_i64 = to_opt_usage_i64(manual_coupon_id)?;
        let company_i64 = to_opt_usage_i64(company_id)?;
        if !currency.iter().all(u8::is_ascii_uppercase) {
            return Err(UsageError::Invalid);
        }
        if coupon_i64.is_none() && company_i64.is_none() {
            return Ok(DiscountCandidateSnapshot {
                manual_rule: None,
                tier_schedules: Vec::new(),
            });
        }
        let raw: String = sqlx::query_scalar(
            "SELECT jsonb_build_object(
                 'manual_rule',
                 CASE WHEN $2::bigint IS NULL THEN NULL ELSE (
                     SELECT jsonb_build_object(
                         'store', r.store,
                         'coupon_id', r.coupon_id,
                         'instance_id', r.instance_id,
                         'code', r.code,
                         'currency', jsonb_build_array(
                             get_byte(r.currency, 0),
                             get_byte(r.currency, 1),
                             get_byte(r.currency, 2)
                         ),
                         'benefit_kind', r.benefit_kind,
                         'usage_limit', r.usage_limit,
                         'per_customer_limit', r.per_customer_limit,
                         'expires_at', r.expires_at,
                         'single_use', r.single_use,
                         'active', r.active,
                         'revision', r.revision,
                         'rule_json', r.rule_json::text,
                         'updated_by', r.updated_by,
                         'updated_at_ms', r.updated_at_ms
                     )
                     FROM baskrel_coupons.rules r
                     WHERE r.store = $1 AND r.coupon_id = $2
                 ) END,
                 'tier_schedules',
                 CASE WHEN $3::bigint IS NULL THEN '[]'::jsonb ELSE COALESCE((
                     SELECT jsonb_agg(
                         jsonb_build_object(
                             'store', t.store,
                             'schedule_id', t.schedule_id,
                             'company_id', t.company_id,
                             'currency', jsonb_build_array(
                                 get_byte(t.currency, 0),
                                 get_byte(t.currency, 1),
                                 get_byte(t.currency, 2)
                             ),
                             'priority', t.priority,
                             'exclude_sale_items', t.exclude_sale_items,
                             'tiers_json', t.tiers_json::text,
                             'active', t.active,
                             'revision', t.revision,
                             'updated_by', t.updated_by,
                             'updated_at_ms', t.updated_at_ms
                         )
                         ORDER BY t.schedule_id ASC
                     )
                     FROM baskrel_coupons.tier_schedules t
                     WHERE t.store = $1 AND t.active AND t.company_id = $3 AND t.currency = $4
                 ), '[]'::jsonb) END
             )::text",
        )
        .bind(store_i64)
        .bind(coupon_i64)
        .bind(company_i64)
        .bind(currency.as_slice())
        .fetch_one(&mut **tx)
        .await
        .map_err(storage_err)?;
        let dto: DiscountCandidatesDto =
            serde_json::from_str(&raw).map_err(|_| UsageError::Invalid)?;
        let manual_rule = match dto.manual_rule {
            None => None,
            Some(row) => {
                let stored = row.into_stored().map_err(map_store_error)?;
                if stored.rule.currency != currency {
                    return Err(UsageError::Conflict);
                }
                Some(RuleSnapshot {
                    rule: stored.rule,
                    revision: stored.revision,
                    active: stored.active,
                })
            }
        };
        let tier_schedules = dto
            .tier_schedules
            .into_iter()
            .map(|row| Ok(row.into_stored().map_err(map_store_error)?.schedule))
            .collect::<Result<Vec<_>, UsageError>>()?;
        Ok(DiscountCandidateSnapshot {
            manual_rule,
            tier_schedules,
        })
    }
}
