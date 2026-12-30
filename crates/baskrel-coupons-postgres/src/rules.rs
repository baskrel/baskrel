use crate::{
    Error, Tx, is_unique_violation, next_revision_i64, require_read_committed, to_currency,
    to_opt_positive_i64, to_positive_i64, to_positive_u64,
};
use baskrel_coupons::{Benefit, Rule};
use baskrel_values::Money;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection, Row};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRule {
    pub store: u64,
    pub instance_id: i64,
    pub code: String,
    pub rule: Rule<[u8; 3]>,
    pub active: bool,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum BenefitDto {
    Percent(u16),
    FixedCart(i64),
    FixedProduct(i64),
    StoreCredit,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleDto {
    id: u64,
    currency: [u8; 3],
    benefit: BenefitDto,
    minimum: Option<i64>,
    maximum: Option<i64>,
    cap: Option<i64>,
    usage_limit: Option<u64>,
    per_customer_limit: Option<u64>,
    item_limit: Option<u64>,
    expires_at: Option<i64>,
    individual_use: bool,
    exclude_sale_items: bool,
    recipient_required: bool,
    first_order_only: bool,
    allowed_roles: Vec<String>,
    excluded_roles: Vec<String>,
    products: Vec<u64>,
    excluded_products: Vec<u64>,
    categories: Vec<u64>,
    excluded_categories: Vec<u64>,
}

impl RuleDto {
    fn from_rule(rule: &Rule<[u8; 3]>) -> Self {
        let benefit = match rule.benefit {
            Benefit::Percent(bps) => BenefitDto::Percent(bps),
            Benefit::FixedCart(money) => BenefitDto::FixedCart(money.minor),
            Benefit::FixedProduct(money) => BenefitDto::FixedProduct(money.minor),
            Benefit::StoreCredit => BenefitDto::StoreCredit,
        };
        Self {
            id: rule.id,
            currency: rule.currency,
            benefit,
            minimum: rule.minimum.map(|m| m.minor),
            maximum: rule.maximum.map(|m| m.minor),
            cap: rule.cap.map(|m| m.minor),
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

    fn into_rule(self) -> Result<Rule<[u8; 3]>, Error> {
        let currency = self.currency;
        let money = |minor: i64| Money::from_minor(minor, currency);
        let benefit = match self.benefit {
            BenefitDto::Percent(bps) => Benefit::Percent(bps),
            BenefitDto::FixedCart(minor) => Benefit::FixedCart(money(minor)),
            BenefitDto::FixedProduct(minor) => Benefit::FixedProduct(money(minor)),
            BenefitDto::StoreCredit => Benefit::StoreCredit,
        };
        let rule = Rule {
            id: self.id,
            currency,
            benefit,
            minimum: self.minimum.map(money),
            maximum: self.maximum.map(money),
            cap: self.cap.map(money),
            usage_limit: self.usage_limit,
            per_customer_limit: self.per_customer_limit,
            item_limit: self.item_limit,
            expires_at: self.expires_at,
            individual_use: self.individual_use,
            exclude_sale_items: self.exclude_sale_items,
            recipient_required: self.recipient_required,
            first_order_only: self.first_order_only,
            allowed_roles: self.allowed_roles,
            excluded_roles: self.excluded_roles,
            products: self.products,
            excluded_products: self.excluded_products,
            categories: self.categories,
            excluded_categories: self.excluded_categories,
        };
        rule.validate()?;
        Ok(rule)
    }
}

fn benefit_kind(benefit: Benefit<[u8; 3]>) -> &'static str {
    match benefit {
        Benefit::Percent(_) => "percent",
        Benefit::FixedCart(_) => "fixed_cart",
        Benefit::FixedProduct(_) => "fixed_product",
        Benefit::StoreCredit => "store_credit",
    }
}

pub(crate) fn normalize_code(code: &str) -> Result<String, Error> {
    if code.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let trimmed = code.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(Error::Invalid);
    }
    Ok(trimmed.to_ascii_uppercase())
}

pub(crate) fn decode_rule_json(raw: &str) -> Result<Rule<[u8; 3]>, Error> {
    let dto: RuleDto = serde_json::from_str(raw).map_err(|_| Error::Invalid)?;
    dto.into_rule()
}

fn encode_rule_json(rule: &Rule<[u8; 3]>) -> Result<String, Error> {
    serde_json::to_string(&RuleDto::from_rule(rule)).map_err(|_| Error::Invalid)
}

#[derive(sqlx::FromRow, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuleRow {
    store: i64,
    coupon_id: i64,
    instance_id: i64,
    code: String,
    currency: Vec<u8>,
    benefit_kind: String,
    usage_limit: Option<i64>,
    per_customer_limit: Option<i64>,
    expires_at: Option<i64>,
    single_use: bool,
    active: bool,
    revision: i64,
    rule_json: String,
    updated_by: i64,
    updated_at_ms: i64,
}

impl RuleRow {
    pub(crate) fn into_stored(self) -> Result<StoredRule, Error> {
        if self.instance_id <= 0 {
            return Err(Error::Invalid);
        }
        let rule = decode_rule_json(&self.rule_json)?;
        let coupon_id = to_positive_u64(self.coupon_id)?;
        let currency = to_currency(&self.currency)?;
        let usage_limit = self.usage_limit.map(to_positive_u64).transpose()?;
        let per_customer_limit = self.per_customer_limit.map(to_positive_u64).transpose()?;
        if rule.id != coupon_id
            || rule.currency != currency
            || benefit_kind(rule.benefit) != self.benefit_kind
            || rule.usage_limit != usage_limit
            || rule.per_customer_limit != per_customer_limit
            || rule.expires_at != self.expires_at
            || (rule.usage_limit == Some(1)) != self.single_use
        {
            return Err(Error::Invalid);
        }
        Ok(StoredRule {
            store: to_positive_u64(self.store)?,
            instance_id: self.instance_id,
            code: self.code,
            rule,
            active: self.active,
            revision: to_positive_u64(self.revision)?,
            updated_by: to_positive_u64(self.updated_by)?,
            updated_at_ms: self.updated_at_ms,
        })
    }
}

#[allow(clippy::too_many_arguments)]
async fn upsert_rule_inner(
    tx: &mut Tx<'_>,
    store: u64,
    code: &str,
    rule: &Rule<[u8; 3]>,
    active: bool,
    expected_revision: Option<u64>,
    expected_instance_id: Option<i64>,
    check_unexhausted: bool,
    actor: u64,
    now_ms: i64,
) -> Result<StoredRule, Error> {
    require_read_committed(tx).await?;
    if now_ms <= 0 {
        return Err(Error::Invalid);
    }
    let store_i64 = to_positive_i64(store)?;
    let actor_i64 = to_positive_i64(actor)?;
    let coupon_id_i64 = to_positive_i64(rule.id)?;
    let normalized = normalize_code(code)?;
    rule.validate()?;
    let usage_limit_i64 = to_opt_positive_i64(rule.usage_limit)?;
    let per_customer_limit_i64 = to_opt_positive_i64(rule.per_customer_limit)?;
    let single_use = rule.usage_limit == Some(1);
    let kind = benefit_kind(rule.benefit);
    let json = encode_rule_json(rule)?;
    let (expected_i64, next_rev_i64) = next_revision_i64(expected_revision)?;

    if check_unexhausted
        && active
        && let Some(lim) = rule.usage_limit
    {
        let prev_usage_limit = match expected_i64 {
            Some(expected) => {
                // Lock rules before reading usage_reservations to match PgCouponUsageStore lock order.
                let locked: Option<(i64, Option<i64>)> = sqlx::query_as(
                    "SELECT revision, usage_limit
                     FROM baskrel_coupons.rules
                     WHERE store = $1 AND coupon_id = $2
                     FOR UPDATE",
                )
                .bind(store_i64)
                .bind(coupon_id_i64)
                .fetch_optional(&mut **tx)
                .await?;
                let Some((revision, prev_limit_i64)) = locked else {
                    return Err(Error::Missing);
                };
                if revision != expected {
                    return Err(Error::Conflict);
                }
                prev_limit_i64.map(to_positive_u64).transpose()?
            }
            None => None,
        };
        if rule.usage_limit != prev_usage_limit {
            let (total, _) = count_active_usage_inner(tx, store_i64, coupon_id_i64, None).await?;
            if total >= lim {
                return Err(Error::Conflict);
            }
        }
    }

    let row = match expected_i64 {
        None => {
            if expected_instance_id.is_some() {
                return Err(Error::Invalid);
            }
            sqlx::query_as::<_, RuleRow>(
                "INSERT INTO baskrel_coupons.rules
                 (store, coupon_id, code, currency, benefit_kind, usage_limit, per_customer_limit,
                  expires_at, single_use, active, revision, rule_json, updated_by, updated_at_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12::text::jsonb, $13, $14)
                 RETURNING store, coupon_id, instance_id, code, currency, benefit_kind, usage_limit,
                           per_customer_limit, expires_at, single_use, active, revision,
                           rule_json::text, updated_by, updated_at_ms",
            )
            .bind(store_i64)
            .bind(coupon_id_i64)
            .bind(&normalized)
            .bind(&rule.currency[..])
            .bind(kind)
            .bind(usage_limit_i64)
            .bind(per_customer_limit_i64)
            .bind(rule.expires_at)
            .bind(single_use)
            .bind(active)
            .bind(next_rev_i64)
            .bind(&json)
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
            })?
        }
        Some(expected) => {
            let updated = match expected_instance_id {
                Some(instance_id) => {
                    if instance_id <= 0 {
                        return Err(Error::Invalid);
                    }
                    sqlx::query_as::<_, RuleRow>(
                        "UPDATE baskrel_coupons.rules
                         SET code = $5,
                             currency = $6,
                             benefit_kind = $7,
                             usage_limit = $8,
                             per_customer_limit = $9,
                             expires_at = $10,
                             single_use = $11,
                             active = $12,
                             revision = $13,
                             rule_json = $14::text::jsonb,
                             updated_by = $15,
                             updated_at_ms = $16
                         WHERE store = $1 AND coupon_id = $2 AND revision = $3 AND instance_id = $4
                         RETURNING store, coupon_id, instance_id, code, currency, benefit_kind, usage_limit,
                                   per_customer_limit, expires_at, single_use, active, revision,
                                   rule_json::text, updated_by, updated_at_ms",
                    )
                    .bind(store_i64)
                    .bind(coupon_id_i64)
                    .bind(expected)
                    .bind(instance_id)
                    .bind(&normalized)
                    .bind(&rule.currency[..])
                    .bind(kind)
                    .bind(usage_limit_i64)
                    .bind(per_customer_limit_i64)
                    .bind(rule.expires_at)
                    .bind(single_use)
                    .bind(active)
                    .bind(next_rev_i64)
                    .bind(&json)
                    .bind(actor_i64)
                    .bind(now_ms)
                    .fetch_optional(&mut **tx)
                    .await
                }
                None => {
                    sqlx::query_as::<_, RuleRow>(
                        "UPDATE baskrel_coupons.rules
                         SET code = $4,
                             currency = $5,
                             benefit_kind = $6,
                             usage_limit = $7,
                             per_customer_limit = $8,
                             expires_at = $9,
                             single_use = $10,
                             active = $11,
                             revision = $12,
                             rule_json = $13::text::jsonb,
                             updated_by = $14,
                             updated_at_ms = $15
                         WHERE store = $1 AND coupon_id = $2 AND revision = $3
                         RETURNING store, coupon_id, instance_id, code, currency, benefit_kind, usage_limit,
                                   per_customer_limit, expires_at, single_use, active, revision,
                                   rule_json::text, updated_by, updated_at_ms",
                    )
                    .bind(store_i64)
                    .bind(coupon_id_i64)
                    .bind(expected)
                    .bind(&normalized)
                    .bind(&rule.currency[..])
                    .bind(kind)
                    .bind(usage_limit_i64)
                    .bind(per_customer_limit_i64)
                    .bind(rule.expires_at)
                    .bind(single_use)
                    .bind(active)
                    .bind(next_rev_i64)
                    .bind(&json)
                    .bind(actor_i64)
                    .bind(now_ms)
                    .fetch_optional(&mut **tx)
                    .await
                }
            }
            .map_err(|err| {
                if is_unique_violation(&err) {
                    Error::Conflict
                } else {
                    Error::Storage(err)
                }
            })?;
            match updated {
                Some(row) => row,
                None => {
                    let exists: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM baskrel_coupons.rules WHERE store = $1 AND coupon_id = $2)",
                    )
                    .bind(store_i64)
                    .bind(coupon_id_i64)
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

#[allow(clippy::too_many_arguments)]
pub async fn upsert_rule(
    tx: &mut Tx<'_>,
    store: u64,
    code: &str,
    rule: &Rule<[u8; 3]>,
    active: bool,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredRule, Error> {
    upsert_rule_inner(
        tx,
        store,
        code,
        rule,
        active,
        expected_revision,
        None,
        false,
        actor,
        now_ms,
    )
    .await
}

/// Insert a new rule or update an existing rule while rejecting active-rule
/// `usage_limit` changes that would immediately exhaust the rule against live
/// `reserved`/`committed` usage.
///
/// When `expected_revision` is `Some`, locks `baskrel_coupons.rules` with
/// `FOR UPDATE` before reading `baskrel_coupons.usage_reservations`, preserving
/// canonical lock order with `PgCouponUsageStore`. Returns `Error::Missing` if
/// the row does not exist and `Error::Conflict` on revision mismatch or when
/// `active_usage_count >= usage_limit`.
#[allow(clippy::too_many_arguments)]
pub async fn upsert_rule_unexhausted(
    tx: &mut Tx<'_>,
    store: u64,
    code: &str,
    rule: &Rule<[u8; 3]>,
    active: bool,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredRule, Error> {
    upsert_rule_inner(
        tx,
        store,
        code,
        rule,
        active,
        expected_revision,
        None,
        true,
        actor,
        now_ms,
    )
    .await
}

/// Insert a new rule (when both `expected_revision` and `expected_instance_id` are `None`)
/// or update an existing rule bound to its exact `(store, coupon_id, revision, instance_id)`.
#[allow(clippy::too_many_arguments)]
pub async fn upsert_rule_checked(
    tx: &mut Tx<'_>,
    store: u64,
    code: &str,
    rule: &Rule<[u8; 3]>,
    active: bool,
    expected_revision: Option<u64>,
    expected_instance_id: Option<i64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredRule, Error> {
    if expected_revision.is_some() != expected_instance_id.is_some() {
        return Err(Error::Invalid);
    }
    upsert_rule_inner(
        tx,
        store,
        code,
        rule,
        active,
        expected_revision,
        expected_instance_id,
        false,
        actor,
        now_ms,
    )
    .await
}

/// Deactivate a rule bound to its exact `(store, coupon_id, revision, instance_id)`.
pub async fn deactivate_rule_checked(
    tx: &mut Tx<'_>,
    store: u64,
    coupon_id: u64,
    expected_revision: u64,
    expected_instance_id: i64,
    actor: u64,
    now_ms: i64,
) -> Result<StoredRule, Error> {
    require_read_committed(tx).await?;
    if now_ms <= 0 || expected_instance_id <= 0 {
        return Err(Error::Invalid);
    }
    let store_i64 = to_positive_i64(store)?;
    let actor_i64 = to_positive_i64(actor)?;
    let coupon_id_i64 = to_positive_i64(coupon_id)?;
    let (expected_opt, next_rev_i64) = next_revision_i64(Some(expected_revision))?;
    let expected_i64 = expected_opt.ok_or(Error::Invalid)?;
    let updated = sqlx::query_as::<_, RuleRow>(
        "UPDATE baskrel_coupons.rules
         SET active = false,
             revision = $5,
             updated_by = $6,
             updated_at_ms = $7
         WHERE store = $1 AND coupon_id = $2 AND revision = $3 AND instance_id = $4
         RETURNING store, coupon_id, instance_id, code, currency, benefit_kind, usage_limit,
                   per_customer_limit, expires_at, single_use, active, revision,
                   rule_json::text, updated_by, updated_at_ms",
    )
    .bind(store_i64)
    .bind(coupon_id_i64)
    .bind(expected_i64)
    .bind(expected_instance_id)
    .bind(next_rev_i64)
    .bind(actor_i64)
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await?;
    match updated {
        Some(row) => row.into_stored(),
        None => {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM baskrel_coupons.rules WHERE store = $1 AND coupon_id = $2)",
            )
            .bind(store_i64)
            .bind(coupon_id_i64)
            .fetch_one(&mut **tx)
            .await?;
            Err(if exists {
                Error::Conflict
            } else {
                Error::Missing
            })
        }
    }
}

pub(crate) fn validate_page(after_coupon_id: Option<u64>, limit: u32) -> Result<i64, Error> {
    if !(1..=500).contains(&limit) {
        return Err(Error::Invalid);
    }
    Ok(to_opt_positive_i64(after_coupon_id)?.unwrap_or(0))
}

/// Return up to `limit` (1–500) rules and their reserved plus committed usage.
/// Includes inactive and expired rules. Pass the last rule ID to continue in ascending order.
pub async fn list_rules(
    tx: &mut Tx<'_>,
    store: u64,
    after_coupon_id: Option<u64>,
    limit: u32,
) -> Result<Vec<(StoredRule, u64)>, Error> {
    let rows = sqlx::query(
        "SELECT store, coupon_id, instance_id, code, currency, benefit_kind, usage_limit,
                per_customer_limit, expires_at, single_use, active, revision,
                rule_json::text, updated_by, updated_at_ms,
                (SELECT COUNT(*) FROM baskrel_coupons.usage_reservations u
                 WHERE u.store = r.store AND u.coupon_id = r.coupon_id
                   AND u.state IN ('reserved', 'committed')) AS active_usage_count
         FROM baskrel_coupons.rules r
         WHERE store = $1 AND coupon_id > $2
         ORDER BY coupon_id LIMIT $3",
    )
    .bind(to_positive_i64(store)?)
    .bind(validate_page(after_coupon_id, limit)?)
    .bind(i64::from(limit))
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|row| {
            let count: i64 = row.try_get("active_usage_count")?;
            Ok((
                RuleRow::from_row(row)?.into_stored()?,
                u64::try_from(count).map_err(|_| Error::Invalid)?,
            ))
        })
        .collect()
}

pub async fn load_rule_by_code(
    tx: &mut Tx<'_>,
    store: u64,
    code: &str,
) -> Result<Option<StoredRule>, Error> {
    let store_i64 = to_positive_i64(store)?;
    let normalized = normalize_code(code)?;
    let row = sqlx::query_as::<_, RuleRow>(
        "SELECT store, coupon_id, instance_id, code, currency, benefit_kind, usage_limit,
                per_customer_limit, expires_at, single_use, active, revision,
                rule_json::text, updated_by, updated_at_ms
         FROM baskrel_coupons.rules
         WHERE store = $1 AND code = $2",
    )
    .bind(store_i64)
    .bind(normalized)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(RuleRow::into_stored).transpose()
}

pub async fn load_rule_by_id(
    tx: &mut Tx<'_>,
    store: u64,
    coupon_id: u64,
) -> Result<Option<StoredRule>, Error> {
    let store_i64 = to_positive_i64(store)?;
    let coupon_id_i64 = to_positive_i64(coupon_id)?;
    let row = sqlx::query_as::<_, RuleRow>(
        "SELECT store, coupon_id, instance_id, code, currency, benefit_kind, usage_limit,
                per_customer_limit, expires_at, single_use, active, revision,
                rule_json::text, updated_by, updated_at_ms
         FROM baskrel_coupons.rules
         WHERE store = $1 AND coupon_id = $2",
    )
    .bind(store_i64)
    .bind(coupon_id_i64)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(RuleRow::into_stored).transpose()
}

pub(crate) async fn count_active_usage_inner(
    db: &mut PgConnection,
    store: i64,
    coupon_id: i64,
    customer_id: Option<i64>,
) -> Result<(u64, Option<u64>), sqlx::Error> {
    let (total, by_customer): (i64, Option<i64>) = sqlx::query_as(
        "SELECT
             COUNT(*)::bigint,
             CASE WHEN $3::bigint IS NULL THEN NULL
                  ELSE COUNT(*) FILTER (WHERE customer_id = $3)::bigint
             END
         FROM baskrel_coupons.usage_reservations
         WHERE store = $1 AND coupon_id = $2 AND state IN ('reserved', 'committed')",
    )
    .bind(store)
    .bind(coupon_id)
    .bind(customer_id)
    .fetch_one(db)
    .await?;
    Ok((
        u64::try_from(total).map_err(|_| sqlx::Error::Decode("negative count".into()))?,
        by_customer
            .map(|n| u64::try_from(n).map_err(|_| sqlx::Error::Decode("negative count".into())))
            .transpose()?,
    ))
}

pub async fn count_active_usage(
    tx: &mut Tx<'_>,
    store: u64,
    coupon_id: u64,
    customer_id: Option<u64>,
) -> Result<(u64, Option<u64>), Error> {
    let store_i64 = to_positive_i64(store)?;
    let coupon_id_i64 = to_positive_i64(coupon_id)?;
    let customer_i64 = to_opt_positive_i64(customer_id)?;
    Ok(count_active_usage_inner(tx, store_i64, coupon_id_i64, customer_i64).await?)
}
