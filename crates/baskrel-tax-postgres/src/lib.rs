//! Effective-dated multi-jurisdiction tax schedule resolver in PostgreSQL.
//!
//! Callers run all writes inside a `READ COMMITTED`
//! transaction so advisory locks serialize writes per normalized
//! `(country, region, postal_prefix, tax_class)` scope and prevent overlapping
//! half-open `[effective_from_ms, effective_to_ms)` windows.
#![forbid(unsafe_code)]

#[cfg(feature = "mcp")]
pub mod mcp;
mod schedules;
pub use schedules::{StoredSchedule, export_schedules_csv, import_schedules_csv, list_schedules};

use std::collections::HashSet;
use std::fmt;

use baskrel_tax::{Rate, Treatment};
use sqlx::{PgConnection, Postgres, Row, Transaction};

const MAX_COUNTRY_BYTES: usize = 64;
const MAX_REGION_BYTES: usize = 64;
const MAX_POSTAL_PREFIX_BYTES: usize = 32;
const MAX_TAX_CLASS_BYTES: usize = 64;
const MAX_RATE_CODE_BYTES: usize = 64;
const MAX_PPM: u32 = 1_000_000;
const ADVISORY_LOCK_SEED: i64 = 0x4254_4158;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Invalid,
    NotFound,
    Overlap,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(err) => write!(f, "database error: {err}"),
            Self::Invalid => write!(f, "invalid tax schedule argument or transaction state"),
            Self::NotFound => write!(f, "tax schedule not found"),
            Self::Overlap => write!(
                f,
                "tax schedule effective window overlaps existing schedule"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(err) => Some(err),
            Self::Invalid | Self::NotFound | Self::Overlap => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(value)
    }
}

/// Destination or schedule jurisdiction. Inputs are normalized to uppercase
/// trimmed ASCII on both write and lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "mcp", derive(serde::Serialize, serde::Deserialize))]
pub struct Jurisdiction {
    pub country: String,
    pub region: Option<String>,
    pub postal_prefix: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "mcp", derive(serde::Serialize, serde::Deserialize))]
pub enum RuleKind {
    Taxable,
    ZeroRated,
    Exempt,
}

impl RuleKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Taxable => "taxable",
            Self::ZeroRated => "zero_rated",
            Self::Exempt => "exempt",
        }
    }

    fn from_db(raw: &str) -> Result<Self, Error> {
        match raw {
            "taxable" => Ok(Self::Taxable),
            "zero_rated" => Ok(Self::ZeroRated),
            "exempt" => Ok(Self::Exempt),
            _ => Err(Error::Invalid),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "mcp", derive(serde::Serialize, serde::Deserialize))]
pub struct RateInput {
    pub code: String,
    pub ppm: u32,
    pub compound: bool,
    pub priority: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "mcp", derive(serde::Serialize, serde::Deserialize))]
pub struct ScheduleInput {
    pub jurisdiction: Jurisdiction,
    pub tax_class: String,
    pub kind: RuleKind,
    pub effective_from_ms: i64,
    pub effective_to_ms: Option<i64>,
    pub rates: Vec<RateInput>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTax {
    pub schedule_id: i64,
    pub kind: RuleKind,
    pub rates: Vec<Rate>,
}

impl ResolvedTax {
    /// Borrow this resolved schedule directly as a `baskrel_tax::Treatment`.
    pub fn as_treatment(&self) -> Treatment<'_> {
        match self.kind {
            RuleKind::Taxable => Treatment::Taxable(&self.rates),
            RuleKind::ZeroRated => Treatment::ZeroRated,
            RuleKind::Exempt => Treatment::Exempt,
        }
    }
}

struct NormalizedJurisdiction {
    country: String,
    region: String,
    postal_prefix: String,
}

struct NormalizedRate {
    code: String,
    ppm: i32,
    compound: bool,
    priority: i32,
}

/// Apply this crate's embedded migrations independently of the host ledger.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_tax_migrations")
        .run(db)
        .await
}

fn ensure_ascii_no_control(raw: &str) -> Result<(), Error> {
    if raw.chars().any(|c| !c.is_ascii() || c.is_ascii_control()) {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn normalize_required_upper(
    raw: &str,
    max_bytes: usize,
    allow_spaces: bool,
) -> Result<String, Error> {
    ensure_ascii_no_control(raw)?;
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > max_bytes
        || (!allow_spaces && trimmed.chars().any(|c| c.is_ascii_whitespace()))
    {
        return Err(Error::Invalid);
    }
    Ok(trimmed.to_ascii_uppercase())
}

fn normalize_region(raw: Option<&str>) -> Result<String, Error> {
    let Some(raw) = raw else {
        return Ok(String::new());
    };
    ensure_ascii_no_control(raw)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.len() > MAX_REGION_BYTES {
        return Err(Error::Invalid);
    }
    Ok(trimmed.to_ascii_uppercase())
}

fn normalize_postal_prefix(raw: Option<&str>) -> Result<String, Error> {
    let Some(raw) = raw else {
        return Ok(String::new());
    };
    ensure_ascii_no_control(raw)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let normalized: String = trimmed
        .chars()
        .filter(|&c| c != ' ' && c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if normalized.is_empty()
        || normalized.len() > MAX_POSTAL_PREFIX_BYTES
        || !normalized.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return Err(Error::Invalid);
    }
    Ok(normalized)
}

fn normalize_jurisdiction(jurisdiction: &Jurisdiction) -> Result<NormalizedJurisdiction, Error> {
    let country = normalize_required_upper(&jurisdiction.country, MAX_COUNTRY_BYTES, false)?;
    let region = normalize_region(jurisdiction.region.as_deref())?;
    let postal_prefix = normalize_postal_prefix(jurisdiction.postal_prefix.as_deref())?;
    if !postal_prefix.is_empty() && region.is_empty() {
        return Err(Error::Invalid);
    }
    Ok(NormalizedJurisdiction {
        country,
        region,
        postal_prefix,
    })
}

fn normalize_tax_class(raw: &str) -> Result<String, Error> {
    ensure_ascii_no_control(raw)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TAX_CLASS_BYTES {
        return Err(Error::Invalid);
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn normalize_rates(kind: RuleKind, rates: &[RateInput]) -> Result<Vec<NormalizedRate>, Error> {
    if kind != RuleKind::Taxable {
        if !rates.is_empty() {
            return Err(Error::Invalid);
        }
        return Ok(Vec::new());
    }
    if rates.is_empty() {
        return Err(Error::Invalid);
    }
    let mut seen = HashSet::with_capacity(rates.len());
    let mut normalized = Vec::with_capacity(rates.len());
    for rate in rates {
        let code = normalize_required_upper(&rate.code, MAX_RATE_CODE_BYTES, true)?;
        if !(1..=MAX_PPM).contains(&rate.ppm) || !seen.insert(code.clone()) {
            return Err(Error::Invalid);
        }
        let ppm = i32::try_from(rate.ppm).map_err(|_| Error::Invalid)?;
        normalized.push(NormalizedRate {
            code,
            ppm,
            compound: rate.compound,
            priority: rate.priority,
        });
    }
    Ok(normalized)
}

async fn ensure_read_committed(db: &mut PgConnection) -> Result<(), Error> {
    let read_committed: bool =
        sqlx::query_scalar("SELECT current_setting('transaction_isolation') = 'read committed'")
            .fetch_one(db)
            .await?;
    if !read_committed {
        return Err(Error::Invalid);
    }
    Ok(())
}

async fn lock_scope(
    tx: &mut Transaction<'_, Postgres>,
    country: &str,
    region: &str,
    postal_prefix: &str,
    tax_class: &str,
) -> Result<(), Error> {
    let key = format!(
        "baskrel_tax:{}:{country}:{}:{region}:{}:{postal_prefix}:{}:{tax_class}",
        country.len(),
        region.len(),
        postal_prefix.len(),
        tax_class.len(),
    );
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, $2))")
        .bind(key)
        .bind(ADVISORY_LOCK_SEED)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn check_overlap(
    tx: &mut Transaction<'_, Postgres>,
    scope: &NormalizedJurisdiction,
    tax_class: &str,
    input: &ScheduleInput,
) -> Result<(), Error> {
    let overlaps: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1
             FROM baskrel_tax.schedules
             WHERE country = $1
               AND region = $2
               AND postal_prefix = $3
               AND tax_class = $4
               AND (effective_to_ms IS NULL OR $5 < effective_to_ms)
               AND ($6::bigint IS NULL OR effective_from_ms < $6)
         )",
    )
    .bind(&scope.country)
    .bind(&scope.region)
    .bind(&scope.postal_prefix)
    .bind(tax_class)
    .bind(input.effective_from_ms)
    .bind(input.effective_to_ms)
    .fetch_one(&mut **tx)
    .await?;
    if overlaps {
        return Err(Error::Overlap);
    }
    Ok(())
}

/// Insert an immutable effective-dated tax schedule and its rate rows.
///
/// Rejects overlapping half-open `[effective_from_ms, effective_to_ms)` windows
/// for the exact same normalized `(country, region, postal_prefix, tax_class)`.
pub async fn define_schedule(
    tx: &mut Transaction<'_, Postgres>,
    input: &ScheduleInput,
) -> Result<i64, Error> {
    let scope = normalize_jurisdiction(&input.jurisdiction)?;
    let tax_class = normalize_tax_class(&input.tax_class)?;
    if input.effective_from_ms < 0
        || input
            .effective_to_ms
            .is_some_and(|end| end <= input.effective_from_ms)
    {
        return Err(Error::Invalid);
    }
    let rates = normalize_rates(input.kind, &input.rates)?;
    ensure_read_committed(tx).await?;
    lock_scope(
        tx,
        &scope.country,
        &scope.region,
        &scope.postal_prefix,
        &tax_class,
    )
    .await?;

    check_overlap(tx, &scope, &tax_class, input).await?;

    let schedule_id: i64 = sqlx::query_scalar(
        "INSERT INTO baskrel_tax.schedules
         (country, region, postal_prefix, tax_class, kind, effective_from_ms, effective_to_ms)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING schedule_id",
    )
    .bind(&scope.country)
    .bind(&scope.region)
    .bind(&scope.postal_prefix)
    .bind(&tax_class)
    .bind(input.kind.as_str())
    .bind(input.effective_from_ms)
    .bind(input.effective_to_ms)
    .fetch_one(&mut **tx)
    .await?;

    for rate in rates {
        sqlx::query(
            "INSERT INTO baskrel_tax.schedule_rates
             (schedule_id, code, ppm, compound, priority)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(schedule_id)
        .bind(rate.code)
        .bind(rate.ppm)
        .bind(rate.compound)
        .bind(rate.priority)
        .execute(&mut **tx)
        .await?;
    }

    Ok(schedule_id)
}

/// Close an open-ended schedule at `effective_to_ms` (exclusive) so a new
/// effective-dated revision can take over cleanly at that timestamp.
pub async fn retire_schedule(
    tx: &mut Transaction<'_, Postgres>,
    schedule_id: i64,
    effective_to_ms: i64,
) -> Result<(), Error> {
    if schedule_id <= 0 || effective_to_ms <= 0 {
        return Err(Error::Invalid);
    }
    let (effective_from_ms, existing_to) = lock_window(tx, schedule_id).await?;
    if existing_to.is_some() || effective_to_ms <= effective_from_ms {
        return Err(Error::Invalid);
    }

    let updated = sqlx::query(
        "UPDATE baskrel_tax.schedules
         SET effective_to_ms = $2
         WHERE schedule_id = $1 AND effective_to_ms IS NULL",
    )
    .bind(schedule_id)
    .bind(effective_to_ms)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Invalid);
    }

    Ok(())
}

/// Remove a whole future schedule. Supply the store's trusted current time.
pub async fn delete_schedule(
    tx: &mut Transaction<'_, Postgres>,
    schedule_id: i64,
    now_ms: i64,
) -> Result<(), Error> {
    if schedule_id <= 0 || now_ms < 0 {
        return Err(Error::Invalid);
    }
    let (start, _) = lock_window(tx, schedule_id).await?;
    if start <= now_ms {
        return Err(Error::Invalid);
    }
    let deleted: Option<i64> = sqlx::query_scalar(
        "WITH removed AS (
             DELETE FROM baskrel_tax.schedules WHERE schedule_id = $1 RETURNING schedule_id
         ), rates AS (
             DELETE FROM baskrel_tax.schedule_rates WHERE schedule_id IN (SELECT schedule_id FROM removed)
         )
         SELECT schedule_id FROM removed",
    )
    .bind(schedule_id)
    .fetch_optional(&mut **tx)
    .await?;
    deleted.ok_or(Error::NotFound)?;
    Ok(())
}

async fn lock_window(
    tx: &mut Transaction<'_, Postgres>,
    schedule_id: i64,
) -> Result<(i64, Option<i64>), Error> {
    ensure_read_committed(tx).await?;

    let scope: Option<(String, String, String, String)> = sqlx::query_as(
        "SELECT country, region, postal_prefix, tax_class
         FROM baskrel_tax.schedules
         WHERE schedule_id = $1",
    )
    .bind(schedule_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((country, region, postal_prefix, tax_class)) = scope else {
        return Err(Error::NotFound);
    };

    lock_scope(tx, &country, &region, &postal_prefix, &tax_class).await?;

    let window: Option<(i64, Option<i64>)> = sqlx::query_as(
        "SELECT effective_from_ms, effective_to_ms
         FROM baskrel_tax.schedules
         WHERE schedule_id = $1
         FOR UPDATE",
    )
    .bind(schedule_id)
    .fetch_optional(&mut **tx)
    .await?;
    window.ok_or(Error::NotFound)
}

/// Resolve the single highest-specificity active tax schedule for `destination`,
/// `tax_class`, and `as_of_ms`: longest matching `postal_prefix`, then exact
/// `region`, then `country` fallback.
pub async fn resolve(
    db: &mut PgConnection,
    destination: &Jurisdiction,
    tax_class: &str,
    as_of_ms: i64,
) -> Result<ResolvedTax, Error> {
    let scope = normalize_jurisdiction(destination)?;
    let tax_class = normalize_tax_class(tax_class)?;

    // A future schedule can disappear between a preview's selection and rate lookup.
    let rows = sqlx::query(
        "SELECT s.schedule_id, s.kind, r.revision_id, r.code, r.ppm, r.compound
         FROM (
         SELECT schedule_id, kind
         FROM baskrel_tax.schedules
         WHERE country = $1
           AND tax_class = $2
           AND effective_from_ms <= $5
           AND (effective_to_ms IS NULL OR $5 < effective_to_ms)
           AND (
               (region = '' AND postal_prefix = '')
               OR ($3 <> '' AND region = $3 AND postal_prefix = '')
               OR (
                   $3 <> ''
                   AND $4 <> ''
                   AND region = $3
                   AND postal_prefix <> ''
                   AND left($4, length(postal_prefix)) = postal_prefix
               )
           )
         ORDER BY length(postal_prefix) DESC, (region <> '') DESC, schedule_id DESC
         LIMIT 1
         ) s LEFT JOIN baskrel_tax.schedule_rates r USING (schedule_id)
         ORDER BY r.compound, r.priority, r.revision_id",
    )
    .bind(&scope.country)
    .bind(&tax_class)
    .bind(&scope.region)
    .bind(&scope.postal_prefix)
    .bind(as_of_ms)
    .fetch_all(db)
    .await?;

    let first = rows.first().ok_or(Error::NotFound)?;
    let schedule_id = first.try_get("schedule_id")?;
    let kind = RuleKind::from_db(first.try_get("kind")?)?;
    let mut rates = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(revision_id) = row.try_get("revision_id")? {
            rates.push(Rate {
                revision_id,
                code: Some(row.try_get("code")?),
                ppm: u32::try_from(row.try_get::<i32, _>("ppm")?).map_err(|_| Error::Invalid)?,
                compound: row.try_get("compound")?,
            });
        }
    }
    if (kind == RuleKind::Taxable && rates.is_empty())
        || (kind != RuleKind::Taxable && !rates.is_empty())
    {
        return Err(Error::Invalid);
    }

    Ok(ResolvedTax {
        schedule_id,
        kind,
        rates,
    })
}
