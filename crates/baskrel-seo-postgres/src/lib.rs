//! Decoupled PostgreSQL adapter for redirects and editorial SEO overrides.
//!
//! Owns the `baskrel_seo` schema and `_baskrel_seo_migrations` ledger with
//! zero triggers, zero stored procedures, and zero cross-schema foreign keys.

#![forbid(unsafe_code)]

#[cfg(feature = "mcp")]
pub mod mcp;

use std::fmt;

use baskrel_seo::audit::normalize_text;
use baskrel_seo::editorial::{
    EditorialOverride, MaxImagePreview, RobotsDirective, SiteSeoSettings,
};
use baskrel_seo::redirects::{
    CompiledRedirectSet, RedirectKind, RedirectRule, RedirectStatus, ResolvedRedirect,
};
use baskrel_seo::social::TwitterCard;
use sqlx::{
    Acquire, PgConnection, Postgres, Row, Transaction,
    postgres::{PgArguments, PgRow},
    query::Query,
};

macro_rules! editorial_columns {
    () => {
        "canonical_path, title_override, description_override, \
         robots_index, robots_follow, robots_noarchive, robots_nosnippet, \
         primary_category, canonical_url_override, og_image_override, \
         focus_keyword, secondary_keywords, meta_keywords_override, \
         og_title_override, og_description_override, og_image_alt_override, \
         twitter_card_override, twitter_title_override, twitter_description_override, \
         twitter_image_override, robots_noimageindex, robots_max_snippet, \
         robots_max_image_preview, robots_max_video_preview, sitemap_exclude, \
         notes, revision, updated_at_ms"
    };
}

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

/// Persisted store-wide SEO defaults with optimistic-locking metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSiteSettings {
    pub settings: SiteSeoSettings,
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

/// Load a single redirect rule by store and rule ID.
pub async fn load_redirect(
    tx: &mut Tx<'_>,
    store: u64,
    id: u64,
) -> Result<Option<StoredRedirect>, Error> {
    let store_i = positive_i64(store)?;
    let id_i = positive_i64(id)?;
    let row = sqlx::query(
        "SELECT id, pattern, kind, status, target, priority, enabled,
                hit_count, last_hit_ms, revision, updated_at_ms
         FROM baskrel_seo.redirects
         WHERE store = $1 AND id = $2",
    )
    .bind(store_i)
    .bind(id_i)
    .fetch_optional(&mut **tx)
    .await?;

    row.as_ref().map(decode_redirect).transpose()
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

    let robots = RobotsColumns::from_directive(entry.robots);
    let twitter_card = entry.twitter_card_override.map(TwitterCard::as_str);

    let row = if expected_revision == 0 {
        let query = sqlx::query(concat!(
            "INSERT INTO baskrel_seo.editorial_overrides (
                 store, canonical_path, title_override, description_override,
                 robots_index, robots_follow, robots_noarchive, robots_nosnippet,
                 primary_category, canonical_url_override, og_image_override,
                 focus_keyword, secondary_keywords, meta_keywords_override,
                 og_title_override, og_description_override, og_image_alt_override,
                 twitter_card_override, twitter_title_override, twitter_description_override,
                 twitter_image_override, robots_noimageindex, robots_max_snippet,
                 robots_max_image_preview, robots_max_video_preview, sitemap_exclude,
                 notes, revision, updated_at_ms
             ) VALUES (
                 $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14,
                 $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, 1, $28
             )
             ON CONFLICT (store, canonical_path) DO NOTHING
             RETURNING ",
            editorial_columns!(),
        ));
        bind_editorial_fields(query, store_i, entry, &robots, twitter_card)
            .bind(now_ms)
            .fetch_optional(&mut **tx)
            .await?
    } else {
        let next_i = expected_i.checked_add(1).ok_or(Error::Invalid)?;
        let query = sqlx::query(concat!(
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
                 focus_keyword = $12,
                 secondary_keywords = $13,
                 meta_keywords_override = $14,
                 og_title_override = $15,
                 og_description_override = $16,
                 og_image_alt_override = $17,
                 twitter_card_override = $18,
                 twitter_title_override = $19,
                 twitter_description_override = $20,
                 twitter_image_override = $21,
                 robots_noimageindex = $22,
                 robots_max_snippet = $23,
                 robots_max_image_preview = $24,
                 robots_max_video_preview = $25,
                 sitemap_exclude = $26,
                 notes = $27,
                 revision = $28,
                 updated_at_ms = $29
             WHERE store = $1 AND canonical_path = $2 AND revision = $30
             RETURNING ",
            editorial_columns!(),
        ));
        bind_editorial_fields(query, store_i, entry, &robots, twitter_card)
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
    let row = sqlx::query(concat!(
        "SELECT ",
        editorial_columns!(),
        " FROM baskrel_seo.editorial_overrides
          WHERE store = $1 AND canonical_path = $2",
    ))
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
    let rows = sqlx::query(concat!(
        "SELECT ",
        editorial_columns!(),
        " FROM baskrel_seo.editorial_overrides
          WHERE store = $1
          ORDER BY canonical_path ASC
          LIMIT $2 OFFSET $3",
    ))
    .bind(store_i)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await?;

    rows.iter().map(decode_editorial).collect()
}

/// Find editorial SEO overrides in `store` whose normalized `focus_keyword` matches `keyword`.
///
/// Whitespace collapsing and Unicode lowercasing happen in Rust so results match
/// `baskrel_seo`'s audit normalization independently of PostgreSQL collation.
pub async fn find_editorial_by_focus_keyword(
    tx: &mut Tx<'_>,
    store: u64,
    keyword: &str,
    limit: i64,
) -> Result<Vec<StoredEditorial>, Error> {
    let store_i = positive_i64(store)?;
    if !(0..=MAX_LIST_LIMIT).contains(&limit) {
        return Err(Error::Invalid);
    }
    let needle = normalize_text(keyword);
    if needle.is_empty() {
        return Err(Error::Invalid);
    }
    if limit == 0 {
        return Ok(Vec::new());
    }
    let candidates = sqlx::query(
        "SELECT canonical_path, focus_keyword
         FROM baskrel_seo.editorial_overrides
         WHERE store = $1 AND focus_keyword IS NOT NULL
         ORDER BY canonical_path ASC",
    )
    .bind(store_i)
    .fetch_all(&mut **tx)
    .await?;

    let mut matching_paths = Vec::new();
    for row in &candidates {
        let focus_keyword: String = row.try_get("focus_keyword")?;
        if normalize_text(&focus_keyword) == needle {
            let path: String = row.try_get("canonical_path")?;
            matching_paths.push(path);
            if matching_paths.len() == limit as usize {
                break;
            }
        }
    }
    if matching_paths.is_empty() {
        return Ok(Vec::new());
    }

    let rows = sqlx::query(concat!(
        "SELECT ",
        editorial_columns!(),
        " FROM baskrel_seo.editorial_overrides
          WHERE store = $1 AND canonical_path = ANY($2)
          ORDER BY canonical_path ASC",
    ))
    .bind(store_i)
    .bind(&matching_paths)
    .fetch_all(&mut **tx)
    .await?;

    rows.iter().map(decode_editorial).collect()
}

/// Load store-wide SEO defaults for `store`.
pub async fn load_site_settings(
    tx: &mut Tx<'_>,
    store: u64,
) -> Result<Option<StoredSiteSettings>, Error> {
    let store_i = positive_i64(store)?;
    let row = sqlx::query(
        "SELECT settings_json::text AS settings_json, revision, updated_at_ms
         FROM baskrel_seo.site_settings
         WHERE store = $1",
    )
    .bind(store_i)
    .fetch_optional(&mut **tx)
    .await?;

    row.as_ref().map(decode_site_settings).transpose()
}

/// Insert (`expected_revision == 0`) or update store-wide SEO defaults with optimistic locking.
pub async fn upsert_site_settings(
    tx: &mut Tx<'_>,
    store: u64,
    settings: &SiteSeoSettings,
    expected_revision: u64,
    now_ms: i64,
) -> Result<StoredSiteSettings, Error> {
    let store_i = positive_i64(store)?;
    let expected_i = i64::try_from(expected_revision).map_err(|_| Error::Invalid)?;
    settings.validate()?;
    let json = serde_json::to_string(settings).map_err(|_| Error::Invalid)?;

    let row = if expected_revision == 0 {
        sqlx::query(
            "INSERT INTO baskrel_seo.site_settings (
                 store, settings_json, revision, updated_at_ms
             ) VALUES ($1, $2::text::jsonb, 1, $3)
             ON CONFLICT (store) DO NOTHING
             RETURNING settings_json::text AS settings_json, revision, updated_at_ms",
        )
        .bind(store_i)
        .bind(&json)
        .bind(now_ms)
        .fetch_optional(&mut **tx)
        .await?
    } else {
        let next_i = expected_i.checked_add(1).ok_or(Error::Invalid)?;
        sqlx::query(
            "UPDATE baskrel_seo.site_settings
             SET settings_json = $2::text::jsonb,
                 revision = $3,
                 updated_at_ms = $4
             WHERE store = $1 AND revision = $5
             RETURNING settings_json::text AS settings_json, revision, updated_at_ms",
        )
        .bind(store_i)
        .bind(&json)
        .bind(next_i)
        .bind(now_ms)
        .bind(expected_i)
        .fetch_optional(&mut **tx)
        .await?
    };

    let row = row.ok_or(Error::Conflict)?;
    decode_site_settings(&row)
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

struct RobotsColumns {
    index: Option<bool>,
    follow: Option<bool>,
    noarchive: Option<bool>,
    nosnippet: Option<bool>,
    noimageindex: Option<bool>,
    max_snippet: Option<i32>,
    max_image_preview: Option<&'static str>,
    max_video_preview: Option<i32>,
}

impl RobotsColumns {
    fn from_directive(directive: Option<RobotsDirective>) -> Self {
        match directive {
            Some(r) => Self {
                index: Some(r.index),
                follow: Some(r.follow),
                noarchive: Some(r.noarchive),
                nosnippet: Some(r.nosnippet),
                noimageindex: Some(r.noimageindex),
                max_snippet: r.max_snippet,
                max_image_preview: r.max_image_preview.map(MaxImagePreview::as_str),
                max_video_preview: r.max_video_preview,
            },
            None => Self {
                index: None,
                follow: None,
                noarchive: None,
                nosnippet: None,
                noimageindex: None,
                max_snippet: None,
                max_image_preview: None,
                max_video_preview: None,
            },
        }
    }
}

fn bind_editorial_fields<'q>(
    query: Query<'q, Postgres, PgArguments>,
    store_i: i64,
    entry: &'q EditorialOverride,
    robots: &RobotsColumns,
    twitter_card: Option<&'static str>,
) -> Query<'q, Postgres, PgArguments> {
    query
        .bind(store_i)
        .bind(&entry.canonical_path)
        .bind(entry.title_override.as_deref())
        .bind(entry.description_override.as_deref())
        .bind(robots.index)
        .bind(robots.follow)
        .bind(robots.noarchive)
        .bind(robots.nosnippet)
        .bind(entry.primary_category.as_deref())
        .bind(entry.canonical_url_override.as_deref())
        .bind(entry.og_image_override.as_deref())
        .bind(entry.focus_keyword.as_deref())
        .bind(entry.secondary_keywords.as_slice())
        .bind(entry.meta_keywords_override.as_deref())
        .bind(entry.og_title_override.as_deref())
        .bind(entry.og_description_override.as_deref())
        .bind(entry.og_image_alt_override.as_deref())
        .bind(twitter_card)
        .bind(entry.twitter_title_override.as_deref())
        .bind(entry.twitter_description_override.as_deref())
        .bind(entry.twitter_image_override.as_deref())
        .bind(robots.noimageindex)
        .bind(robots.max_snippet)
        .bind(robots.max_image_preview)
        .bind(robots.max_video_preview)
        .bind(entry.sitemap_exclude)
        .bind(entry.notes.as_deref())
}

fn decode_editorial(row: &PgRow) -> Result<StoredEditorial, Error> {
    let canonical_path: String = row.try_get("canonical_path")?;
    let title_override: Option<String> = row.try_get("title_override")?;
    let description_override: Option<String> = row.try_get("description_override")?;
    let robots_index: Option<bool> = row.try_get("robots_index")?;
    let robots_follow: Option<bool> = row.try_get("robots_follow")?;
    let robots_noarchive: Option<bool> = row.try_get("robots_noarchive")?;
    let robots_nosnippet: Option<bool> = row.try_get("robots_nosnippet")?;
    let robots_noimageindex: Option<bool> = row.try_get("robots_noimageindex")?;
    let robots_max_snippet: Option<i32> = row.try_get("robots_max_snippet")?;
    let robots_max_image_preview: Option<String> = row.try_get("robots_max_image_preview")?;
    let robots_max_video_preview: Option<i32> = row.try_get("robots_max_video_preview")?;
    let primary_category: Option<String> = row.try_get("primary_category")?;
    let canonical_url_override: Option<String> = row.try_get("canonical_url_override")?;
    let og_image_override: Option<String> = row.try_get("og_image_override")?;
    let focus_keyword: Option<String> = row.try_get("focus_keyword")?;
    let secondary_keywords: Vec<String> = row.try_get("secondary_keywords")?;
    let meta_keywords_override: Option<String> = row.try_get("meta_keywords_override")?;
    let og_title_override: Option<String> = row.try_get("og_title_override")?;
    let og_description_override: Option<String> = row.try_get("og_description_override")?;
    let og_image_alt_override: Option<String> = row.try_get("og_image_alt_override")?;
    let twitter_card_raw: Option<String> = row.try_get("twitter_card_override")?;
    let twitter_title_override: Option<String> = row.try_get("twitter_title_override")?;
    let twitter_description_override: Option<String> =
        row.try_get("twitter_description_override")?;
    let twitter_image_override: Option<String> = row.try_get("twitter_image_override")?;
    let sitemap_exclude: Option<bool> = row.try_get("sitemap_exclude")?;
    let notes: Option<String> = row.try_get("notes")?;
    let revision = parse_positive_u64(row.try_get("revision")?)?;
    let updated_at_ms: i64 = row.try_get("updated_at_ms")?;

    let robots = match (
        robots_index,
        robots_follow,
        robots_noarchive,
        robots_nosnippet,
        robots_noimageindex,
        robots_max_snippet,
        robots_max_image_preview,
        robots_max_video_preview,
    ) {
        (
            Some(index),
            Some(follow),
            Some(noarchive),
            Some(nosnippet),
            Some(noimageindex),
            max_snippet,
            max_image_preview_raw,
            max_video_preview,
        ) => Some(RobotsDirective {
            index,
            follow,
            noarchive,
            nosnippet,
            noimageindex,
            max_snippet,
            max_image_preview: max_image_preview_raw
                .as_deref()
                .map(MaxImagePreview::parse)
                .transpose()?,
            max_video_preview,
        }),
        (None, None, None, None, None, None, None, None) => None,
        _ => return Err(Error::Invalid),
    };

    let twitter_card_override = twitter_card_raw
        .as_deref()
        .map(TwitterCard::parse)
        .transpose()?;

    let entry = EditorialOverride {
        canonical_path,
        title_override,
        description_override,
        robots,
        primary_category,
        canonical_url_override,
        og_image_override,
        focus_keyword,
        secondary_keywords,
        meta_keywords_override,
        og_title_override,
        og_description_override,
        og_image_alt_override,
        twitter_card_override,
        twitter_title_override,
        twitter_description_override,
        twitter_image_override,
        sitemap_exclude,
        notes,
    };
    entry.validate()?;

    Ok(StoredEditorial {
        entry,
        revision,
        updated_at_ms,
    })
}

fn decode_site_settings(row: &PgRow) -> Result<StoredSiteSettings, Error> {
    let raw: String = row.try_get("settings_json")?;
    let revision = parse_positive_u64(row.try_get("revision")?)?;
    let updated_at_ms: i64 = row.try_get("updated_at_ms")?;
    let settings: SiteSeoSettings = serde_json::from_str(&raw).map_err(|_| Error::Invalid)?;
    settings.validate()?;
    Ok(StoredSiteSettings {
        settings,
        revision,
        updated_at_ms,
    })
}
