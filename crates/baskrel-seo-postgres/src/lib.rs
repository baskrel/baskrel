//! Decoupled PostgreSQL adapter for redirects and editorial SEO overrides.
//!
//! Owns the `baskrel_seo` schema and `_baskrel_seo_migrations` ledger with
//! zero triggers, zero stored procedures, and zero cross-schema foreign keys.

#![forbid(unsafe_code)]

use std::fmt;

use baskrel_seo::editorial::{EditorialOverride, RobotsDirective};
use baskrel_seo::redirects::{
    CompiledRedirectSet, RedirectKind, RedirectRule, RedirectStatus, ResolvedRedirect,
};
use sqlx::{Acquire, PgConnection, Postgres, Row, Transaction, postgres::PgRow};

pub type Tx<'a> = Transaction<'a, Postgres>;

const MAX_LIST_LIMIT: i64 = 1000;
const MAX_PATH_LEN: usize = 2048;

/// Errors returned by the PostgreSQL SEO adapter.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Seo(baskrel_seo::Error),
    Invalid,
    Conflict,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(err) => write!(f, "SEO database error: {err}"),
            Self::Seo(err) => write!(f, "invalid SEO data: {err}"),
            Self::Invalid => f.write_str("invalid SEO adapter argument or persisted state"),
            Self::Conflict => f.write_str("SEO record conflict or stale revision"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(err) => Some(err),
            Self::Seo(err) => Some(err),
            Self::Invalid | Self::Conflict => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<baskrel_seo::Error> for Error {
    fn from(error: baskrel_seo::Error) -> Self {
        Self::Seo(error)
    }
}

/// Persisted redirect rule with hit counters and optimistic-locking metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRedirect {
    pub rule: RedirectRule,
    pub hit_count: u64,
    pub last_hit_ms: Option<i64>,
    pub revision: u64,
    pub updated_at_ms: i64,
}

/// Persisted editorial SEO override with optimistic-locking metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEditorial {
    pub entry: EditorialOverride,
    pub revision: u64,
    pub updated_at_ms: i64,
}

/// Apply the `baskrel_seo` schema migrations using `_baskrel_seo_migrations`.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_seo_migrations")
        .run(db)
        .await
}

/// Insert (`expected_revision == 0`) or update a redirect rule with optimistic locking.
///
/// Updates preserve `hit_count` and `last_hit_ms` and increment `revision`.
pub async fn upsert_redirect(
    tx: &mut Tx<'_>,
    store: u64,
    rule: &RedirectRule,
    expected_revision: u64,
    now_ms: i64,
) -> Result<StoredRedirect, Error> {
    let store_i = positive_i64(store)?;
    let id_i = positive_i64(rule.id)?;
    let expected_i = i64::try_from(expected_revision).map_err(|_| Error::Invalid)?;
    rule.validate()?;
    let kind_str = kind_to_str(rule.kind);
    let status_i = i32::from(rule.status.code());

    let row = if expected_revision == 0 {
        sqlx::query(
            "INSERT INTO baskrel_seo.redirects (
                 store, id, pattern, kind, status, target, priority, enabled,
                 hit_count, last_hit_ms, revision, updated_at_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 0, NULL, 1, $9)
             ON CONFLICT DO NOTHING
             RETURNING id, pattern, kind, status, target, priority, enabled,
                       hit_count, last_hit_ms, revision, updated_at_ms",
        )
        .bind(store_i)
        .bind(id_i)
        .bind(&rule.pattern)
        .bind(kind_str)
        .bind(status_i)
        .bind(rule.target.as_deref())
        .bind(rule.priority)
        .bind(rule.enabled)
        .bind(now_ms)
        .fetch_optional(&mut **tx)
        .await?
    } else {
        let next_i = expected_i.checked_add(1).ok_or(Error::Invalid)?;
        // Run UPDATE inside a savepoint so a 23505 unique collision on
        // (store, kind, pattern) leaves the caller's transaction usable.
        let mut sp = tx.begin().await?;
        let res = sqlx::query(
            "UPDATE baskrel_seo.redirects
             SET pattern = $3,
                 kind = $4,
                 status = $5,
                 target = $6,
                 priority = $7,
                 enabled = $8,
                 revision = $9,
                 updated_at_ms = $10
             WHERE store = $1 AND id = $2 AND revision = $11
             RETURNING id, pattern, kind, status, target, priority, enabled,
                       hit_count, last_hit_ms, revision, updated_at_ms",
        )
        .bind(store_i)
        .bind(id_i)
        .bind(&rule.pattern)
        .bind(kind_str)
        .bind(status_i)
        .bind(rule.target.as_deref())
        .bind(rule.priority)
        .bind(rule.enabled)
        .bind(next_i)
        .bind(now_ms)
        .bind(expected_i)
        .fetch_optional(&mut *sp)
        .await;
        match map_unique_conflict(res) {
            Ok(Some(row)) => {
                sp.commit().await?;
                Some(row)
            }
            Ok(None) => {
                sp.rollback().await?;
                None
            }
            Err(Error::Conflict) => {
                sp.rollback().await?;
                return Err(Error::Conflict);
            }
            Err(err) => {
                let _ = sp.rollback().await;
                return Err(err);
            }
        }
    };

    let row = row.ok_or(Error::Conflict)?;
    decode_redirect(&row)
}

/// Delete a redirect rule when its persisted revision matches `expected_revision`.
pub async fn delete_redirect(
    tx: &mut Tx<'_>,
    store: u64,
    id: u64,
    expected_revision: u64,
) -> Result<(), Error> {
    let store_i = positive_i64(store)?;
    let id_i = positive_i64(id)?;
    let expected_i = positive_i64(expected_revision)?;

    let done = sqlx::query(
        "DELETE FROM baskrel_seo.redirects
         WHERE store = $1 AND id = $2 AND revision = $3",
    )
    .bind(store_i)
    .bind(id_i)
    .bind(expected_i)
    .execute(&mut **tx)
    .await?;

    if done.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// Load redirect rules for `store`, ordered deterministically by `(priority ASC, id ASC)`.
pub async fn load_redirects(
    tx: &mut Tx<'_>,
    store: u64,
    include_disabled: bool,
) -> Result<Vec<StoredRedirect>, Error> {
    let store_i = positive_i64(store)?;
    let rows = sqlx::query(
        "SELECT id, pattern, kind, status, target, priority, enabled,
                hit_count, last_hit_ms, revision, updated_at_ms
         FROM baskrel_seo.redirects
         WHERE store = $1 AND ($2 OR enabled)
         ORDER BY priority ASC, id ASC",
    )
    .bind(store_i)
    .bind(include_disabled)
    .fetch_all(&mut **tx)
    .await?;

    rows.iter().map(decode_redirect).collect()
}

const MAX_HIT_RECORD_ATTEMPTS: usize = 4;

async fn resolve_redirect_with_meta(
    tx: &mut Tx<'_>,
    store: u64,
    path: &str,
) -> Result<Option<(ResolvedRedirect, StoredRedirect)>, Error> {
    let stored = load_redirects(tx, store, false).await?;
    let rules: Vec<RedirectRule> = stored.iter().map(|s| s.rule.clone()).collect();
    let compiled = CompiledRedirectSet::new(&rules)?;
    let Some(resolved) = compiled.resolve(path)? else {
        return Ok(None);
    };
    let matched = stored
        .into_iter()
        .find(|s| s.rule.id == resolved.rule_id)
        .ok_or(Error::Invalid)?;
    Ok(Some((resolved, matched)))
}

/// Resolve `path` against the store's enabled redirects without modifying hit counters.
pub async fn resolve_redirect(
    tx: &mut Tx<'_>,
    store: u64,
    path: &str,
) -> Result<Option<ResolvedRedirect>, Error> {
    Ok(resolve_redirect_with_meta(tx, store, path)
        .await?
        .map(|(resolved, _)| resolved))
}

/// Resolve `path` against enabled redirects, incrementing `hit_count` and advancing
/// `last_hit_ms` monotonically only when the persisted rule still matches the resolved revision.
///
/// Retries up to 4 total attempts (3 retries) if a concurrent mutation changes or deletes the matched rule.
pub async fn resolve_and_record_hit(
    tx: &mut Tx<'_>,
    store: u64,
    path: &str,
    now_ms: i64,
) -> Result<Option<ResolvedRedirect>, Error> {
    let store_i = positive_i64(store)?;
    for _ in 0..MAX_HIT_RECORD_ATTEMPTS {
        let Some((resolved, matched)) = resolve_redirect_with_meta(tx, store, path).await? else {
            return Ok(None);
        };
        let rule_id_i = positive_i64(matched.rule.id)?;
        let rev_i = positive_i64(matched.revision)?;
        let kind_str = kind_to_str(matched.rule.kind);
        let status_i = i32::from(matched.rule.status.code());

        let done = sqlx::query(
            "UPDATE baskrel_seo.redirects
             SET hit_count = hit_count + 1,
                 last_hit_ms = CASE
                     WHEN last_hit_ms IS NULL THEN $8
                     ELSE GREATEST(last_hit_ms, $8)
                 END
             WHERE store = $1
               AND id = $2
               AND revision = $3
               AND enabled = true
               AND kind = $4
               AND pattern = $5
               AND status = $6
               AND target IS NOT DISTINCT FROM $7
               AND priority = $9",
        )
        .bind(store_i)
        .bind(rule_id_i)
        .bind(rev_i)
        .bind(kind_str)
        .bind(&matched.rule.pattern)
        .bind(status_i)
        .bind(matched.rule.target.as_deref())
        .bind(now_ms)
        .bind(matched.rule.priority)
        .execute(&mut **tx)
        .await?;

        if done.rows_affected() == 1 {
            return Ok(Some(resolved));
        }
    }
    Err(Error::Conflict)
}

/// Insert (`expected_revision == 0`) or update an editorial SEO override with optimistic locking.
pub async fn upsert_editorial(
    tx: &mut Tx<'_>,
    store: u64,
    entry: &EditorialOverride,
    expected_revision: u64,
    now_ms: i64,
) -> Result<StoredEditorial, Error> {
    let store_i = positive_i64(store)?;
    let expected_i = i64::try_from(expected_revision).map_err(|_| Error::Invalid)?;
    entry.validate()?;

    let (robots_index, robots_follow, robots_noarchive, robots_nosnippet) = match entry.robots {
        Some(r) => (
            Some(r.index),
            Some(r.follow),
            Some(r.noarchive),
            Some(r.nosnippet),
        ),
        None => (None, None, None, None),
    };

    let row = if expected_revision == 0 {
        sqlx::query(
            "INSERT INTO baskrel_seo.editorial_overrides (
                 store, canonical_path, title_override, description_override,
                 robots_index, robots_follow, robots_noarchive, robots_nosnippet,
                 primary_category, canonical_url_override, og_image_override,
                 revision, updated_at_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 1, $12)
             ON CONFLICT (store, canonical_path) DO NOTHING
             RETURNING canonical_path, title_override, description_override,
                       robots_index, robots_follow, robots_noarchive, robots_nosnippet,
                       primary_category, canonical_url_override, og_image_override,
                       revision, updated_at_ms",
        )
        .bind(store_i)
        .bind(&entry.canonical_path)
        .bind(entry.title_override.as_deref())
        .bind(entry.description_override.as_deref())
        .bind(robots_index)
        .bind(robots_follow)
        .bind(robots_noarchive)
        .bind(robots_nosnippet)
        .bind(entry.primary_category.as_deref())
        .bind(entry.canonical_url_override.as_deref())
        .bind(entry.og_image_override.as_deref())
        .bind(now_ms)
        .fetch_optional(&mut **tx)
        .await?
    } else {
        let next_i = expected_i.checked_add(1).ok_or(Error::Invalid)?;
        sqlx::query(
            "UPDATE baskrel_seo.editorial_overrides
             SET title_override = $3,
                 description_override = $4,
                 robots_index = $5,
                 robots_follow = $6,
                 robots_noarchive = $7,
                 robots_nosnippet = $8,
                 primary_category = $9,
                 canonical_url_override = $10,
                 og_image_override = $11,
                 revision = $12,
                 updated_at_ms = $13
             WHERE store = $1 AND canonical_path = $2 AND revision = $14
             RETURNING canonical_path, title_override, description_override,
                       robots_index, robots_follow, robots_noarchive, robots_nosnippet,
                       primary_category, canonical_url_override, og_image_override,
                       revision, updated_at_ms",
        )
        .bind(store_i)
        .bind(&entry.canonical_path)
        .bind(entry.title_override.as_deref())
        .bind(entry.description_override.as_deref())
        .bind(robots_index)
        .bind(robots_follow)
        .bind(robots_noarchive)
        .bind(robots_nosnippet)
        .bind(entry.primary_category.as_deref())
        .bind(entry.canonical_url_override.as_deref())
        .bind(entry.og_image_override.as_deref())
        .bind(next_i)
        .bind(now_ms)
        .bind(expected_i)
        .fetch_optional(&mut **tx)
        .await?
    };

    let row = row.ok_or(Error::Conflict)?;
    decode_editorial(&row)
}

/// Load a single editorial SEO override by store and canonical path.
pub async fn load_editorial(
    tx: &mut Tx<'_>,
    store: u64,
    canonical_path: &str,
) -> Result<Option<StoredEditorial>, Error> {
    let store_i = positive_i64(store)?;
    if canonical_path.is_empty() || canonical_path.len() > MAX_PATH_LEN {
        return Err(Error::Invalid);
    }
    let row = sqlx::query(
        "SELECT canonical_path, title_override, description_override,
                robots_index, robots_follow, robots_noarchive, robots_nosnippet,
                primary_category, canonical_url_override, og_image_override,
                revision, updated_at_ms
         FROM baskrel_seo.editorial_overrides
         WHERE store = $1 AND canonical_path = $2",
    )
    .bind(store_i)
    .bind(canonical_path)
    .fetch_optional(&mut **tx)
    .await?;

    row.as_ref().map(decode_editorial).transpose()
}

/// List editorial SEO overrides for `store` ordered by `canonical_path ASC`.
pub async fn list_editorial(
    tx: &mut Tx<'_>,
    store: u64,
    limit: i64,
    offset: i64,
) -> Result<Vec<StoredEditorial>, Error> {
    let store_i = positive_i64(store)?;
    if !(0..=MAX_LIST_LIMIT).contains(&limit) || offset < 0 {
        return Err(Error::Invalid);
    }
    let rows = sqlx::query(
        "SELECT canonical_path, title_override, description_override,
                robots_index, robots_follow, robots_noarchive, robots_nosnippet,
                primary_category, canonical_url_override, og_image_override,
                revision, updated_at_ms
         FROM baskrel_seo.editorial_overrides
         WHERE store = $1
         ORDER BY canonical_path ASC
         LIMIT $2 OFFSET $3",
    )
    .bind(store_i)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await?;

    rows.iter().map(decode_editorial).collect()
}

/// Delete an editorial SEO override when its persisted revision matches `expected_revision`.
pub async fn delete_editorial(
    tx: &mut Tx<'_>,
    store: u64,
    canonical_path: &str,
    expected_revision: u64,
) -> Result<(), Error> {
    let store_i = positive_i64(store)?;
    let expected_i = positive_i64(expected_revision)?;
    if canonical_path.is_empty() || canonical_path.len() > MAX_PATH_LEN {
        return Err(Error::Invalid);
    }
    let done = sqlx::query(
        "DELETE FROM baskrel_seo.editorial_overrides
         WHERE store = $1 AND canonical_path = $2 AND revision = $3",
    )
    .bind(store_i)
    .bind(canonical_path)
    .bind(expected_i)
    .execute(&mut **tx)
    .await?;

    if done.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn positive_i64(value: u64) -> Result<i64, Error> {
    if value == 0 {
        return Err(Error::Invalid);
    }
    i64::try_from(value).map_err(|_| Error::Invalid)
}

fn parse_positive_u64(value: i64) -> Result<u64, Error> {
    if value <= 0 {
        return Err(Error::Invalid);
    }
    Ok(value as u64)
}

fn kind_to_str(kind: RedirectKind) -> &'static str {
    match kind {
        RedirectKind::Exact => "exact",
        RedirectKind::Prefix => "prefix",
        RedirectKind::Regex => "regex",
    }
}

fn parse_kind(raw: &str) -> Result<RedirectKind, Error> {
    match raw {
        "exact" => Ok(RedirectKind::Exact),
        "prefix" => Ok(RedirectKind::Prefix),
        "regex" => Ok(RedirectKind::Regex),
        _ => Err(Error::Invalid),
    }
}

fn map_unique_conflict<T>(res: Result<T, sqlx::Error>) -> Result<T, Error> {
    match res {
        Ok(value) => Ok(value),
        Err(sqlx::Error::Database(db_err)) if db_err.code().as_deref() == Some("23505") => {
            Err(Error::Conflict)
        }
        Err(err) => Err(Error::Database(err)),
    }
}

fn decode_redirect(row: &PgRow) -> Result<StoredRedirect, Error> {
    let id = parse_positive_u64(row.try_get("id")?)?;
    let pattern: String = row.try_get("pattern")?;
    let kind_raw: String = row.try_get("kind")?;
    let status_raw: i32 = row.try_get("status")?;
    let target: Option<String> = row.try_get("target")?;
    let priority: i32 = row.try_get("priority")?;
    let enabled: bool = row.try_get("enabled")?;
    let hit_count_raw: i64 = row.try_get("hit_count")?;
    let last_hit_ms: Option<i64> = row.try_get("last_hit_ms")?;
    let revision = parse_positive_u64(row.try_get("revision")?)?;
    let updated_at_ms: i64 = row.try_get("updated_at_ms")?;

    let status_code = u16::try_from(status_raw).map_err(|_| Error::Invalid)?;
    let hit_count = u64::try_from(hit_count_raw).map_err(|_| Error::Invalid)?;
    let rule = RedirectRule {
        id,
        pattern,
        kind: parse_kind(&kind_raw)?,
        status: RedirectStatus::from_code(status_code)?,
        target,
        priority,
        enabled,
    };
    rule.validate()?;

    Ok(StoredRedirect {
        rule,
        hit_count,
        last_hit_ms,
        revision,
        updated_at_ms,
    })
}

fn decode_editorial(row: &PgRow) -> Result<StoredEditorial, Error> {
    let canonical_path: String = row.try_get("canonical_path")?;
    let title_override: Option<String> = row.try_get("title_override")?;
    let description_override: Option<String> = row.try_get("description_override")?;
    let robots_index: Option<bool> = row.try_get("robots_index")?;
    let robots_follow: Option<bool> = row.try_get("robots_follow")?;
    let robots_noarchive: Option<bool> = row.try_get("robots_noarchive")?;
    let robots_nosnippet: Option<bool> = row.try_get("robots_nosnippet")?;
    let primary_category: Option<String> = row.try_get("primary_category")?;
    let canonical_url_override: Option<String> = row.try_get("canonical_url_override")?;
    let og_image_override: Option<String> = row.try_get("og_image_override")?;
    let revision = parse_positive_u64(row.try_get("revision")?)?;
    let updated_at_ms: i64 = row.try_get("updated_at_ms")?;

    let robots = match (
        robots_index,
        robots_follow,
        robots_noarchive,
        robots_nosnippet,
    ) {
        (Some(index), Some(follow), Some(noarchive), Some(nosnippet)) => Some(RobotsDirective {
            index,
            follow,
            noarchive,
            nosnippet,
        }),
        (None, None, None, None) => None,
        _ => return Err(Error::Invalid),
    };

    let entry = EditorialOverride {
        canonical_path,
        title_override,
        description_override,
        robots,
        primary_category,
        canonical_url_override,
        og_image_override,
    };
    entry.validate()?;

    Ok(StoredEditorial {
        entry,
        revision,
        updated_at_ms,
    })
}
