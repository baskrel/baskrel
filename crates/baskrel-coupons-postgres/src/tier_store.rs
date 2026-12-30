use crate::{
    Error, PgCouponUsageStore, Tx, is_unique_violation, next_revision_i64, require_read_committed,
    to_currency, to_positive_i64, to_positive_u64,
};
use baskrel_companies::{Choice, Purchase};
use baskrel_coupons::Line;
use baskrel_coupons::tier::{TierDiscountQuote, TierDiscountRule, select_best_tier};
use baskrel_coupons::usage::{TierScheduleStore, UsageError};
use baskrel_pricing::Tier;
use baskrel_values::ExactAmount;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredTierSchedule {
    pub store: u64,
    pub schedule: TierDiscountRule<[u8; 3]>,
    pub active: bool,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TierDto {
    minimum_minor: i64,
    basis_points: u16,
}

#[cfg(feature = "mcp")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TierDiscountRuleDto {
    id: u64,
    revision: u64,
    company_id: u64,
    currency: [u8; 3],
    priority: i32,
    tiers: Vec<TierDto>,
    exclude_sale_items: bool,
}

#[cfg(feature = "mcp")]
pub(crate) fn decode_tier_schedule_json(raw: &str) -> Result<TierDiscountRule<[u8; 3]>, Error> {
    let dto: TierDiscountRuleDto = serde_json::from_str(raw).map_err(|_| Error::Invalid)?;
    let rule = TierDiscountRule {
        id: dto.id,
        revision: dto.revision,
        company_id: dto.company_id,
        currency: dto.currency,
        priority: dto.priority,
        tiers: dto
            .tiers
            .into_iter()
            .map(|t| Tier::new(t.minimum_minor, t.basis_points))
            .collect(),
        exclude_sale_items: dto.exclude_sale_items,
    };
    rule.validate()?;
    Ok(rule)
}

fn encode_tiers_json(tiers: &[Tier]) -> Result<String, Error> {
    let dtos: Vec<TierDto> = tiers
        .iter()
        .map(|t| TierDto {
            minimum_minor: t.minimum_minor,
            basis_points: t.basis_points,
        })
        .collect();
    serde_json::to_string(&dtos).map_err(|_| Error::Invalid)
}

fn decode_tiers_json(raw: &str) -> Result<Vec<Tier>, Error> {
    let dtos: Vec<TierDto> = serde_json::from_str(raw).map_err(|_| Error::Invalid)?;
    Ok(dtos
        .into_iter()
        .map(|t| Tier::new(t.minimum_minor, t.basis_points))
        .collect())
}

#[derive(sqlx::FromRow, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TierScheduleRow {
    store: i64,
    schedule_id: i64,
    company_id: i64,
    currency: Vec<u8>,
    priority: i32,
    exclude_sale_items: bool,
    tiers_json: String,
    active: bool,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
}

impl TierScheduleRow {
    pub(crate) fn into_stored(self) -> Result<StoredTierSchedule, Error> {
        let revision = to_positive_u64(self.revision)?;
        let schedule = TierDiscountRule {
            id: to_positive_u64(self.schedule_id)?,
            revision,
            company_id: to_positive_u64(self.company_id)?,
            currency: to_currency(&self.currency)?,
            priority: self.priority,
            tiers: decode_tiers_json(&self.tiers_json)?,
            exclude_sale_items: self.exclude_sale_items,
        };
        schedule.validate()?;
        Ok(StoredTierSchedule {
            store: to_positive_u64(self.store)?,
            schedule,
            active: self.active,
            revision,
            updated_by: to_positive_u64(self.updated_by)?,
            updated_at_ms: self.updated_at_ms,
        })
    }
}

pub async fn upsert_tier_schedule(
    tx: &mut Tx<'_>,
    store: u64,
    schedule: &TierDiscountRule<[u8; 3]>,
    active: bool,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredTierSchedule, Error> {
    require_read_committed(tx).await?;
    if now_ms <= 0 {
        return Err(Error::Invalid);
    }
    let store_i64 = to_positive_i64(store)?;
    let actor_i64 = to_positive_i64(actor)?;
    let schedule_id_i64 = to_positive_i64(schedule.id)?;
    let company_id_i64 = to_positive_i64(schedule.company_id)?;
    schedule.validate()?;
    let tiers_json = encode_tiers_json(&schedule.tiers)?;
    let (expected_i64, next_rev_i64) = next_revision_i64(expected_revision)?;

    let row = match expected_i64 {
        None => sqlx::query_as::<_, TierScheduleRow>(
            "INSERT INTO baskrel_coupons.tier_schedules
             (store, schedule_id, company_id, currency, priority, exclude_sale_items,
              tiers_json, active, revision, updated_by, updated_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7::text::jsonb, $8, $9, $10, $11)
             RETURNING store, schedule_id, company_id, currency, priority, exclude_sale_items,
                       tiers_json::text, active, revision, updated_by, updated_at_ms",
        )
        .bind(store_i64)
        .bind(schedule_id_i64)
        .bind(company_id_i64)
        .bind(&schedule.currency[..])
        .bind(schedule.priority)
        .bind(schedule.exclude_sale_items)
        .bind(&tiers_json)
        .bind(active)
        .bind(next_rev_i64)
        .bind(actor_i64)
        .bind(now_ms)
        .fetch_one(&mut **tx)
        .await
        .map_err(|err| {
            if is_unique_violation(&err) {
                Error::Conflict
            } else {
                Error::Storage(err)
            }
        })?,
        Some(expected) => {
            let updated = sqlx::query_as::<_, TierScheduleRow>(
                "UPDATE baskrel_coupons.tier_schedules
                 SET company_id = $4,
                     currency = $5,
                     priority = $6,
                     exclude_sale_items = $7,
                     tiers_json = $8::text::jsonb,
                     active = $9,
                     revision = $10,
                     updated_by = $11,
                     updated_at_ms = $12
                 WHERE store = $1 AND schedule_id = $2 AND revision = $3
                 RETURNING store, schedule_id, company_id, currency, priority, exclude_sale_items,
                           tiers_json::text, active, revision, updated_by, updated_at_ms",
            )
            .bind(store_i64)
            .bind(schedule_id_i64)
            .bind(expected)
            .bind(company_id_i64)
            .bind(&schedule.currency[..])
            .bind(schedule.priority)
            .bind(schedule.exclude_sale_items)
            .bind(&tiers_json)
            .bind(active)
            .bind(next_rev_i64)
            .bind(actor_i64)
            .bind(now_ms)
            .fetch_optional(&mut **tx)
            .await?;
            match updated {
                Some(row) => row,
                None => {
                    let exists: bool = sqlx::query_scalar(
                        "SELECT EXISTS(
                             SELECT 1 FROM baskrel_coupons.tier_schedules
                             WHERE store = $1 AND schedule_id = $2
                         )",
                    )
                    .bind(store_i64)
                    .bind(schedule_id_i64)
                    .fetch_one(&mut **tx)
                    .await?;
                    return Err(if exists {
                        Error::Conflict
                    } else {
                        Error::Missing
                    });
                }
            }
        }
    };

    row.into_stored()
}

pub async fn list_tier_schedules_for_companies(
    tx: &mut Tx<'_>,
    store: u64,
    company_ids: &[u64],
) -> Result<Vec<TierDiscountRule<[u8; 3]>>, Error> {
    let store_i64 = to_positive_i64(store)?;
    if company_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = company_ids
        .iter()
        .copied()
        .map(to_positive_i64)
        .collect::<Result<_, _>>()?;
    let rows = sqlx::query_as::<_, TierScheduleRow>(
        "SELECT store, schedule_id, company_id, currency, priority, exclude_sale_items,
                tiers_json::text, active, revision, updated_by, updated_at_ms
         FROM baskrel_coupons.tier_schedules
         WHERE store = $1 AND active AND company_id = ANY($2)
         ORDER BY schedule_id ASC",
    )
    .bind(store_i64)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|row| Ok(row.into_stored()?.schedule))
        .collect()
}

pub(crate) async fn list_tier_schedules_for_company_currency(
    tx: &mut Tx<'_>,
    store: u64,
    company_id: u64,
    currency: [u8; 3],
) -> Result<Vec<TierDiscountRule<[u8; 3]>>, Error> {
    let store_i64 = to_positive_i64(store)?;
    let company_id_i64 = to_positive_i64(company_id)?;
    let rows = sqlx::query_as::<_, TierScheduleRow>(
        "SELECT store, schedule_id, company_id, currency, priority, exclude_sale_items,
                tiers_json::text, active, revision, updated_by, updated_at_ms
         FROM baskrel_coupons.tier_schedules
         WHERE store = $1 AND active AND company_id = $2 AND currency = $3
         ORDER BY schedule_id ASC",
    )
    .bind(store_i64)
    .bind(company_id_i64)
    .bind(currency.as_slice())
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|row| Ok(row.into_stored()?.schedule))
        .collect()
}

pub async fn select_buyer_tier_discount(
    tx: &mut Tx<'_>,
    store: u64,
    purchase: &Purchase,
    spend: ExactAmount<[u8; 3]>,
    lines: &[Line<'_, [u8; 3]>],
) -> Result<Option<TierDiscountQuote<[u8; 3]>>, Error> {
    if store == 0 || purchase.scope().buyer.store != store {
        return Err(Error::Invalid);
    }
    match purchase.scope().choice {
        Choice::Personal => Ok(None),
        Choice::Company(company_id) => {
            let schedules =
                list_tier_schedules_for_company_currency(tx, store, company_id, spend.currency)
                    .await?;
            Ok(select_best_tier(&schedules, &[company_id], spend, lines)?)
        }
    }
}

impl TierScheduleStore<Transaction<'_, Postgres>> for PgCouponUsageStore {
    async fn load_active_tier_schedules(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        store: u64,
        company_id: u64,
        currency: [u8; 3],
    ) -> Result<Vec<TierDiscountRule<[u8; 3]>>, UsageError> {
        if !currency.iter().all(u8::is_ascii_uppercase) {
            return Err(UsageError::Invalid);
        }
        list_tier_schedules_for_company_currency(tx, store, company_id, currency)
            .await
            .map_err(crate::usage_store::map_store_error)
    }
}
