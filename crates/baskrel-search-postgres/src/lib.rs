//! Decoupled PostgreSQL full-text and trigram search adapter.
//!
//! Stores normalized text, pure-Rust trigram arrays, materialized `tsvector`
//! values, and facet tables strictly inside the `baskrel_search` schema with
//! zero triggers, zero stored procedures, and zero cross-schema foreign keys.

#![forbid(unsafe_code)]

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt;

use baskrel_search::{
    Availability, Dictionary, FacetBuckets, FacetCount, SearchDocument, SearchHit, SearchQuery,
    SearchResult, SortOrder, Visibility, normalize_text, query_tokens, trigrams,
    validate_sql_ident,
};
use sqlx::{AssertSqlSafe, Executor, PgConnection, Postgres, QueryBuilder, Row, Transaction};

#[cfg(test)]
mod benchmark;
mod catalogue;
mod limits;
mod pool;
mod projection;
mod refresh;

pub use limits::{SearchLimits, search_limits, set_search_limits};
pub use pool::SearchPool;
pub use projection::publish;
pub use refresh::{
    Change, Work, activate, begin_build, claim, complete_scan, enqueue, finish, freshness,
    lock_for_stage, retire, stage,
};

pub type Tx<'a> = Transaction<'a, Postgres>;

const MAX_UPSERT_ATTEMPTS: usize = 16;

/// Errors returned by the PostgreSQL search adapter.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Invalid(baskrel_search::Error),
    InvalidState,
    Conflict,
    Busy,
    Timeout,
    MissingExtension,
    ExtensionSchemaMismatch,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(err) => write!(f, "search database error: {err}"),
            Self::Invalid(err) => write!(f, "invalid search input: {err}"),
            Self::Busy => f.write_str("search capacity is occupied"),
            Self::Timeout => f.write_str("search timed out"),
            Self::Conflict => f.write_str("search revision or build conflict"),
            Self::InvalidState => f.write_str("invalid persisted search state"),
            Self::MissingExtension => f.write_str("required search extension is not installed"),
            Self::ExtensionSchemaMismatch => {
                f.write_str("search extension is installed in a different schema")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(err) => Some(err),
            Self::Invalid(err) => Some(err),
            Self::Busy
            | Self::Timeout
            | Self::Conflict
            | Self::InvalidState
            | Self::MissingExtension
            | Self::ExtensionSchemaMismatch => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<baskrel_search::Error> for Error {
    fn from(error: baskrel_search::Error) -> Self {
        Self::Invalid(error)
    }
}

/// Optional schema location for `unaccent` and `pg_trgm`.
///
/// Leaving `schema` as `None` runs purely on materialized `tsvector` values and
/// pure-Rust trigram Jaccard overlap with zero PostgreSQL extension dependency.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExtensionConfig {
    pub schema: Option<String>,
}

impl ExtensionConfig {
    /// Build a validated configuration pointing at a dedicated extension schema.
    pub fn with_schema(schema: impl Into<String>) -> Result<Self, Error> {
        let schema = schema.into();
        validate_sql_ident(&schema)?;
        Ok(Self {
            schema: Some(schema),
        })
    }

    fn validated_schema(&self) -> Result<Option<&str>, Error> {
        match self.schema.as_deref() {
            Some(schema) => {
                validate_sql_ident(schema)?;
                Ok(Some(schema))
            }
            None => Ok(None),
        }
    }
}

/// Observed schema placement of `unaccent` and `pg_trgm`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExtensionStatus {
    pub unaccent_schema: Option<String>,
    pub pg_trgm_schema: Option<String>,
}

/// Outcome of a revision-monotonic document upsert.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpsertOutcome {
    Applied { revision: u64 },
    AlreadyCurrent { revision: u64 },
    Stale { current_revision: u64 },
}

/// Apply the `baskrel_search` schema migrations using `_baskrel_search_migrations`.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_search_migrations")
        .run(db)
        .await
}

/// Install `unaccent` and `pg_trgm` into the validated `schema`.
///
/// Returns [`Error::ExtensionSchemaMismatch`] without modifying extensions if
/// either extension already resides in a different schema.
pub async fn install_extensions(db: &mut PgConnection, schema: &str) -> Result<(), Error> {
    validate_sql_ident(schema)?;
    let before = read_extension_status(&mut *db).await?;
    ensure_no_schema_mismatch(&before, schema)?;

    // SAFETY: `schema` passed `validate_sql_ident` (`^[a-z_][a-z0-9_]{0,62}$`).
    let create_schema = format!("CREATE SCHEMA IF NOT EXISTS \"{schema}\"");
    sqlx::query(AssertSqlSafe(create_schema))
        .execute(&mut *db)
        .await?;
    let create_unaccent =
        format!("CREATE EXTENSION IF NOT EXISTS unaccent WITH SCHEMA \"{schema}\"");
    sqlx::query(AssertSqlSafe(create_unaccent))
        .execute(&mut *db)
        .await?;
    let create_trgm = format!("CREATE EXTENSION IF NOT EXISTS pg_trgm WITH SCHEMA \"{schema}\"");
    sqlx::query(AssertSqlSafe(create_trgm))
        .execute(&mut *db)
        .await?;

    let after = read_extension_status(&mut *db).await?;
    verify_extensions_in_schema(&after, schema)
}

/// Inspect where `unaccent` and `pg_trgm` are installed.
///
/// When `schema` is `Some(expected)`, validates `expected` and returns
/// [`Error::MissingExtension`] or [`Error::ExtensionSchemaMismatch`] if either
/// extension is missing or resides in a different schema.
pub async fn probe_extensions(
    tx: &mut Tx<'_>,
    schema: Option<&str>,
) -> Result<ExtensionStatus, Error> {
    if let Some(expected) = schema {
        validate_sql_ident(expected)?;
    }
    let status = read_extension_status(&mut **tx).await?;
    if let Some(expected) = schema {
        verify_extensions_in_schema(&status, expected)?;
    }
    Ok(status)
}

/// Upsert a document inside a caller-managed transaction with monotonic revision control.
///
/// Both `upsert` and `delete` serialize on `baskrel_search.document_revisions`
/// via `SELECT ... FOR UPDATE` and `INSERT ... ON CONFLICT DO NOTHING` under
/// `READ COMMITTED`, preventing stale upserts from resurrecting deleted documents.
pub async fn upsert(
    tx: &mut Tx<'_>,
    doc: &SearchDocument,
    dictionary: Dictionary,
    extensions: &ExtensionConfig,
) -> Result<UpsertOutcome, Error> {
    doc.validate()?;
    let dict_name = dictionary.pg_config()?;
    let regconfig = regconfig_sql(&dictionary)?;
    let store = positive_i64(doc.store)?;
    let doc_id = positive_i64(doc.doc_id)?;
    let revision = positive_i64(doc.revision)?;
    let ext_schema = validated_and_probed_schema(tx, extensions).await?;

    let combined = doc.combined_text();
    let normalized = normalize_text(&combined);
    let doc_trigrams: Vec<String> = trigrams(&combined).into_iter().collect();
    let categories: Vec<String> = doc.categories.iter().cloned().collect();
    let tags: Vec<String> = doc.tags.iter().cloned().collect();
    let currency = doc.currency.map(currency_to_string);
    let (attr_keys, attr_values) = flatten_attributes(&doc.attributes);
    let vector_input = if ext_schema.is_some() {
        combined.as_str()
    } else {
        normalized.as_str()
    };

    for _ in 0..MAX_UPSERT_ATTEMPTS {
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT revision
             FROM baskrel_search.document_revisions
             WHERE store = $1 AND doc_id = $2
             FOR UPDATE",
        )
        .bind(store)
        .bind(doc_id)
        .fetch_optional(&mut **tx)
        .await?;

        if let Some(existing_revision) = existing {
            let current = parse_positive_u64(existing_revision)?;
            if doc.revision < current {
                return Ok(UpsertOutcome::Stale {
                    current_revision: current,
                });
            }
            if doc.revision == current {
                return Ok(UpsertOutcome::AlreadyCurrent { revision: current });
            }

            sqlx::query(
                "UPDATE baskrel_search.document_revisions
                 SET revision = $3,
                     deleted = false,
                     updated_at_ms = $4
                 WHERE store = $1 AND doc_id = $2",
            )
            .bind(store)
            .bind(doc_id)
            .bind(revision)
            .bind(doc.updated_at_ms)
            .execute(&mut **tx)
            .await?;

            // Use ON CONFLICT DO UPDATE because a previously deleted document is absent from `documents`.
            let upsert_doc_sql = format!(
                "INSERT INTO baskrel_search.documents (
                     store, doc_id, revision, sku, title, body, visibility, availability,
                     price_cents, currency, categories, tags, normalized_text, trigrams,
                     dictionary, search_vector, updated_at_ms
                 ) VALUES (
                     $1, $2, $3, $4, $5, $6, $7, $8,
                     $9, $10, $11, $12, $13, $14,
                     $15, {}, $17
                 )
                 ON CONFLICT (store, doc_id) DO UPDATE SET
                     revision = EXCLUDED.revision,
                     sku = EXCLUDED.sku,
                     title = EXCLUDED.title,
                     body = EXCLUDED.body,
                     visibility = EXCLUDED.visibility,
                     availability = EXCLUDED.availability,
                     price_cents = EXCLUDED.price_cents,
                     currency = EXCLUDED.currency,
                     categories = EXCLUDED.categories,
                     tags = EXCLUDED.tags,
                     normalized_text = EXCLUDED.normalized_text,
                     trigrams = EXCLUDED.trigrams,
                     dictionary = EXCLUDED.dictionary,
                     search_vector = EXCLUDED.search_vector,
                     updated_at_ms = EXCLUDED.updated_at_ms",
                upsert_vector_sql(&regconfig, ext_schema, "$16")
            );
            // SAFETY: `regconfig` and `ext_schema` are validated identifiers only; all data is bound.
            sqlx::query(AssertSqlSafe(upsert_doc_sql))
                .bind(store)
                .bind(doc_id)
                .bind(revision)
                .bind(doc.sku.as_deref())
                .bind(&doc.title)
                .bind(&doc.body)
                .bind(doc.visibility.as_str())
                .bind(doc.availability.as_str())
                .bind(doc.price_cents)
                .bind(currency.as_deref())
                .bind(&categories)
                .bind(&tags)
                .bind(&normalized)
                .bind(&doc_trigrams)
                .bind(dict_name)
                .bind(vector_input)
                .bind(doc.updated_at_ms)
                .execute(&mut **tx)
                .await?;

            sqlx::query(
                "DELETE FROM baskrel_search.document_attributes WHERE store = $1 AND doc_id = $2",
            )
            .bind(store)
            .bind(doc_id)
            .execute(&mut **tx)
            .await?;

            insert_attributes(tx, store, doc_id, &attr_keys, &attr_values).await?;
            return Ok(UpsertOutcome::Applied {
                revision: doc.revision,
            });
        }

        let inserted_rev: Option<i64> = sqlx::query_scalar(
            "INSERT INTO baskrel_search.document_revisions (
                 store, doc_id, revision, deleted, updated_at_ms
             ) VALUES ($1, $2, $3, false, $4)
             ON CONFLICT (store, doc_id) DO NOTHING
             RETURNING revision",
        )
        .bind(store)
        .bind(doc_id)
        .bind(revision)
        .bind(doc.updated_at_ms)
        .fetch_optional(&mut **tx)
        .await?;

        if inserted_rev.is_some() {
            let insert_sql = format!(
                "INSERT INTO baskrel_search.documents (
                     store, doc_id, revision, sku, title, body, visibility, availability,
                     price_cents, currency, categories, tags, normalized_text, trigrams,
                     dictionary, search_vector, updated_at_ms
                 ) VALUES (
                     $1, $2, $3, $4, $5, $6, $7, $8,
                     $9, $10, $11, $12, $13, $14,
                     $15, {}, $17
                 )",
                upsert_vector_sql(&regconfig, ext_schema, "$16")
            );
            // SAFETY: `regconfig` and `ext_schema` are validated identifiers only; all data is bound.
            sqlx::query(AssertSqlSafe(insert_sql))
                .bind(store)
                .bind(doc_id)
                .bind(revision)
                .bind(doc.sku.as_deref())
                .bind(&doc.title)
                .bind(&doc.body)
                .bind(doc.visibility.as_str())
                .bind(doc.availability.as_str())
                .bind(doc.price_cents)
                .bind(currency.as_deref())
                .bind(&categories)
                .bind(&tags)
                .bind(&normalized)
                .bind(&doc_trigrams)
                .bind(dict_name)
                .bind(vector_input)
                .bind(doc.updated_at_ms)
                .execute(&mut **tx)
                .await?;

            insert_attributes(tx, store, doc_id, &attr_keys, &attr_values).await?;
            return Ok(UpsertOutcome::Applied {
                revision: doc.revision,
            });
        }
    }

    Err(Error::InvalidState)
}

/// Delete a document (and cascade its attributes) within a single store using a
/// persistent monotonic revision tombstone in `baskrel_search.document_revisions`.
pub async fn delete(
    tx: &mut Tx<'_>,
    store: u64,
    doc_id: u64,
    revision: u64,
) -> Result<bool, Error> {
    let store = positive_i64(store)?;
    let doc_id = positive_i64(doc_id)?;
    let revision_i = positive_i64(revision)?;

    for _ in 0..MAX_UPSERT_ATTEMPTS {
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT revision
             FROM baskrel_search.document_revisions
             WHERE store = $1 AND doc_id = $2
             FOR UPDATE",
        )
        .bind(store)
        .bind(doc_id)
        .fetch_optional(&mut **tx)
        .await?;

        if let Some(existing_revision) = existing {
            let current = parse_positive_u64(existing_revision)?;
            if revision <= current {
                return Ok(false);
            }
            sqlx::query(
                "UPDATE baskrel_search.document_revisions
                 SET revision = $3,
                     deleted = true
                 WHERE store = $1 AND doc_id = $2",
            )
            .bind(store)
            .bind(doc_id)
            .bind(revision_i)
            .execute(&mut **tx)
            .await?;

            let done = sqlx::query(
                "DELETE FROM baskrel_search.documents WHERE store = $1 AND doc_id = $2",
            )
            .bind(store)
            .bind(doc_id)
            .execute(&mut **tx)
            .await?;
            return Ok(done.rows_affected() > 0);
        }

        let inserted_rev: Option<i64> = sqlx::query_scalar(
            "INSERT INTO baskrel_search.document_revisions (
                 store, doc_id, revision, deleted, updated_at_ms
             ) VALUES ($1, $2, $3, true, 0)
             ON CONFLICT (store, doc_id) DO NOTHING
             RETURNING revision",
        )
        .bind(store)
        .bind(doc_id)
        .bind(revision_i)
        .fetch_optional(&mut **tx)
        .await?;

        if inserted_rev.is_some() {
            let done = sqlx::query(
                "DELETE FROM baskrel_search.documents WHERE store = $1 AND doc_id = $2",
            )
            .bind(store)
            .bind(doc_id)
            .execute(&mut **tx)
            .await?;
            return Ok(done.rows_affected() > 0);
        }
    }

    Err(Error::InvalidState)
}

/// Execute a store-scoped search returning hits, total count, and exact facet buckets
/// from a single statement snapshot.
///
/// Use a short READ COMMITTED transaction. Repeated searches share a slot
/// until transaction end. Roll back on any error, including busy or timeout.
pub async fn search(
    tx: &mut Tx<'_>,
    query: &SearchQuery,
    extensions: &ExtensionConfig,
) -> Result<SearchResult, Error> {
    DocumentQuery::new(query, extensions)?
        .execute(tx, None)
        .await
}

struct DocumentQuery<'a> {
    query: &'a SearchQuery,
    store: i64,
    regconfig: String,
    ext_schema: Option<&'a str>,
}

impl<'a> DocumentQuery<'a> {
    fn new(query: &'a SearchQuery, extensions: &'a ExtensionConfig) -> Result<Self, Error> {
        query.validate()?;
        Ok(Self {
            query,
            store: positive_i64(query.store)?,
            regconfig: regconfig_sql(&query.dictionary)?,
            ext_schema: extensions.validated_schema()?,
        })
    }

    async fn execute(
        self,
        tx: &mut Tx<'_>,
        managed: Option<(tokio::time::Instant, &SearchPool)>,
    ) -> Result<SearchResult, Error> {
        limits::with_admission(tx, managed, self.ext_schema, async |tx| {
            search_documents(tx, self.query, self.store, &self.regconfig, self.ext_schema).await
        })
        .await
    }
}

async fn search_documents(
    tx: &mut Tx<'_>,
    query: &SearchQuery,
    store: i64,
    regconfig: &str,
    ext_schema: Option<&str>,
) -> Result<SearchResult, Error> {
    let has_non_empty_text = query
        .text
        .as_deref()
        .is_some_and(|raw| !raw.trim().is_empty());
    let tokens = query
        .text
        .as_deref()
        .map(query_tokens)
        .transpose()?
        .unwrap_or_default();
    if has_non_empty_text && tokens.is_empty() {
        return Ok(SearchResult::default());
    }
    let has_text = !tokens.is_empty();
    let norm_q = tokens.join(" ");
    let tsquery_expr = tokens.join(" & ");
    let fuzzy_threshold = if has_text {
        query.fuzzy_threshold
    } else {
        None
    };
    let q_tri: Vec<String> = if fuzzy_threshold.is_some() {
        trigrams(&norm_q).into_iter().collect()
    } else {
        Vec::new()
    };

    let mut visibilities = vec![Visibility::Public.as_str().to_owned()];
    if query.include_hidden {
        visibilities.push(Visibility::Hidden.as_str().to_owned());
    }
    if query.include_archived {
        visibilities.push(Visibility::Archived.as_str().to_owned());
    }

    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new("");
    if has_text {
        push_text_ctes(
            &mut qb,
            store,
            &visibilities,
            query,
            regconfig,
            ext_schema,
            &tsquery_expr,
            &norm_q,
            &q_tri,
            fuzzy_threshold,
        );
    } else {
        qb.push(
            "WITH matched AS MATERIALIZED (
                SELECT
                    d.store, d.doc_id, d.sku, d.title, d.visibility, d.availability,
                    d.price_cents, d.currency, d.categories, d.tags, d.updated_at_ms,
                    0.0::float8 AS score
                FROM baskrel_search.documents d
                WHERE d.store = ",
        );
        qb.push_bind(store);
        qb.push(" AND d.visibility = ANY(");
        qb.push_bind(visibilities);
        qb.push("::text[])");
        push_facet_predicates(&mut qb, query);
        qb.push("), ");
    }

    let order_by = order_by_sql(query.sort);
    qb.push(
        "page AS (
            SELECT
                doc_id, sku, title, visibility, availability,
                price_cents, currency, score, updated_at_ms,
                ROW_NUMBER() OVER (ORDER BY ",
    );
    qb.push(order_by);
    qb.push(")::bigint AS sort_pos FROM matched ORDER BY ");
    qb.push(order_by);
    qb.push(" LIMIT ");
    qb.push_bind(i64::from(query.limit));
    qb.push(" OFFSET ");
    qb.push_bind(i64::from(query.offset));
    qb.push(
        ")
        SELECT
            'total'::text AS row_kind,
            NULL::bigint AS doc_id,
            NULL::text AS sku,
            NULL::text AS title,
            NULL::text AS visibility,
            NULL::text AS availability,
            NULL::bigint AS price_cents,
            NULL::text AS currency,
            NULL::float8 AS score,
            NULL::bigint AS updated_at_ms,
            NULL::text AS facet_key,
            NULL::text AS facet_value,
            pg_catalog.count(*)::bigint AS facet_count,
            0::bigint AS sort_pos
        FROM matched
        UNION ALL
        SELECT
            'hit'::text,
            p.doc_id, p.sku, p.title, p.visibility, p.availability,
            p.price_cents, p.currency, p.score, p.updated_at_ms,
            NULL::text, NULL::text, NULL::bigint, p.sort_pos
        FROM page p
        UNION ALL
        SELECT
            'category'::text,
            NULL::bigint, NULL::text, NULL::text, NULL::text, NULL::text,
            NULL::bigint, NULL::text, NULL::float8, NULL::bigint,
            NULL::text, c.val, pg_catalog.count(DISTINCT m.doc_id)::bigint, 0::bigint
        FROM matched m
        CROSS JOIN LATERAL pg_catalog.unnest(m.categories) AS c(val)
        GROUP BY c.val
        UNION ALL
        SELECT
            'tag'::text,
            NULL::bigint, NULL::text, NULL::text, NULL::text, NULL::text,
            NULL::bigint, NULL::text, NULL::float8, NULL::bigint,
            NULL::text, t.val, pg_catalog.count(DISTINCT m.doc_id)::bigint, 0::bigint
        FROM matched m
        CROSS JOIN LATERAL pg_catalog.unnest(m.tags) AS t(val)
        GROUP BY t.val
        UNION ALL
        SELECT
            'availability'::text,
            NULL::bigint, NULL::text, NULL::text, NULL::text, NULL::text,
            NULL::bigint, NULL::text, NULL::float8, NULL::bigint,
            NULL::text, m.availability, pg_catalog.count(*)::bigint, 0::bigint
        FROM matched m
        GROUP BY m.availability
        UNION ALL
        SELECT
            'attribute'::text,
            NULL::bigint, NULL::text, NULL::text, NULL::text, NULL::text,
            NULL::bigint, NULL::text, NULL::float8, NULL::bigint,
            da.attr_key, da.attr_value, pg_catalog.count(*)::bigint, 0::bigint
        FROM matched m
        JOIN baskrel_search.document_attributes da
          ON da.store = m.store AND da.doc_id = m.doc_id
        GROUP BY da.attr_key, da.attr_value",
    );

    let rows = qb.build().fetch_all(&mut **tx).await?;
    let (hits, total, facets) = decode_search_result(rows, |_, hit| Ok(hit))?;
    Ok(SearchResult {
        hits,
        total,
        facets,
    })
}

#[allow(clippy::too_many_arguments)]
fn push_text_ctes(
    qb: &mut QueryBuilder<Postgres>,
    store: i64,
    visibilities: &[String],
    query: &SearchQuery,
    regconfig: &str,
    ext_schema: Option<&str>,
    tsquery_expr: &str,
    norm_q: &str,
    q_tri: &[String],
    fuzzy_threshold: Option<f64>,
) {
    qb.push("WITH params AS (SELECT ");
    match ext_schema {
        Some(schema) => {
            // SAFETY: `regconfig` and `schema` are validated identifiers only.
            qb.push(format!(
                "pg_catalog.to_tsquery({regconfig}, \"{schema}\".unaccent('\"{schema}\".unaccent'::pg_catalog.regdictionary, "
            ));
            qb.push_bind(tsquery_expr.to_owned());
            qb.push(")) AS tsq");
        }
        None => {
            // SAFETY: `regconfig` is a validated identifier only.
            qb.push(format!("pg_catalog.to_tsquery({regconfig}, "));
            qb.push_bind(tsquery_expr.to_owned());
            qb.push(") AS tsq");
        }
    }
    if let Some(threshold) = fuzzy_threshold {
        qb.push(", ");
        qb.push_bind(q_tri.to_vec());
        qb.push("::text[] AS q_tri, ");
        qb.push_bind(threshold);
        qb.push("::float8 AS threshold");
        if ext_schema.is_some() {
            qb.push(", ");
            qb.push_bind(norm_q.to_owned());
            qb.push("::text AS norm_q");
        }
    }
    qb.push(
        "),
        filtered AS (
            SELECT
                d.store, d.doc_id, d.sku, d.title, d.visibility, d.availability,
                d.price_cents, d.currency, d.categories, d.tags, d.updated_at_ms,
                (d.search_vector @@ p.tsq) AS fts_match,
                pg_catalog.ts_rank_cd(d.search_vector, p.tsq)::float8 AS fts_rank, ",
    );
    if fuzzy_threshold.is_some() {
        qb.push(jaccard_overlap_sql());
        qb.push(" AS jaccard_sim, ");
        if let Some(schema) = ext_schema {
            qb.push(format!(
                "\"{schema}\".similarity(d.normalized_text, p.norm_q)::float8 AS pg_sim, "
            ));
        } else {
            qb.push("0.0::float8 AS pg_sim, ");
        }
        qb.push("p.threshold AS threshold ");
    } else {
        qb.push("0.0::float8 AS jaccard_sim, 0.0::float8 AS pg_sim ");
    }
    qb.push(
        "FROM baskrel_search.documents d
         CROSS JOIN params p
         WHERE d.store = ",
    );
    qb.push_bind(store);
    qb.push(" AND d.visibility = ANY(");
    qb.push_bind(visibilities.to_vec());
    qb.push("::text[])");
    push_facet_predicates(qb, query);
    if fuzzy_threshold.is_some() {
        qb.push(" AND (d.search_vector @@ p.tsq OR d.trigrams && p.q_tri");
        if let Some(schema) = ext_schema {
            qb.push(format!(
                " OR \"{schema}\".similarity(d.normalized_text, p.norm_q)::float8 >= p.threshold"
            ));
        }
        qb.push(")");
    } else {
        qb.push(" AND d.search_vector @@ p.tsq");
    }
    qb.push(
        "),
        matched AS MATERIALIZED (
            SELECT
                f.store, f.doc_id, f.sku, f.title, f.visibility, f.availability,
                f.price_cents, f.currency, f.categories, f.tags, f.updated_at_ms, ",
    );
    if fuzzy_threshold.is_some() {
        qb.push(
            "(f.fts_rank + GREATEST(f.jaccard_sim, f.pg_sim)) AS score
             FROM filtered f
             WHERE f.fts_match OR GREATEST(f.jaccard_sim, f.pg_sim) >= f.threshold), ",
        );
    } else {
        qb.push(
            "f.fts_rank AS score
             FROM filtered f), ",
        );
    }
}

fn push_facet_predicates(qb: &mut QueryBuilder<Postgres>, query: &SearchQuery) {
    let facets = &query.facets;
    if !facets.categories.is_empty() {
        let categories: Vec<String> = facets.categories.iter().cloned().collect();
        qb.push(" AND d.categories && ");
        qb.push_bind(categories);
        qb.push("::text[]");
    }
    if !facets.tags.is_empty() {
        let tags: Vec<String> = facets.tags.iter().cloned().collect();
        qb.push(" AND d.tags && ");
        qb.push_bind(tags);
        qb.push("::text[]");
    }
    if !facets.availability.is_empty() {
        let availabilities: Vec<String> = facets
            .availability
            .iter()
            .map(|a| a.as_str().to_owned())
            .collect();
        qb.push(" AND d.availability = ANY(");
        qb.push_bind(availabilities);
        qb.push("::text[])");
    }
    for (key, values) in &facets.attributes {
        if values.is_empty() {
            continue;
        }
        let vals: Vec<String> = values.iter().cloned().collect();
        qb.push(
            " AND EXISTS (
                SELECT 1
                FROM baskrel_search.document_attributes da
                WHERE da.store = d.store
                  AND da.doc_id = d.doc_id
                  AND da.attr_key = ",
        );
        qb.push_bind(key.clone());
        qb.push(" AND da.attr_value = ANY(");
        qb.push_bind(vals);
        qb.push("::text[]))");
    }
    if let Some(currency) = facets.currency {
        qb.push(" AND d.currency = ");
        qb.push_bind(currency_to_string(currency));
        if let Some(min) = facets.min_price_cents {
            qb.push(" AND d.price_cents >= ");
            qb.push_bind(min);
        }
        if let Some(max) = facets.max_price_cents {
            qb.push(" AND d.price_cents <= ");
            qb.push_bind(max);
        }
    }
}

fn decode_search_result<T>(
    rows: Vec<sqlx::postgres::PgRow>,
    map_hit: impl Fn(&sqlx::postgres::PgRow, SearchHit) -> Result<T, Error>,
) -> Result<(Vec<T>, u64, FacetBuckets), Error> {
    let mut total = 0u64;
    let mut hits_with_pos: Vec<(i64, T)> = Vec::new();
    let mut categories = Vec::new();
    let mut tags = Vec::new();
    let mut availability = Vec::new();
    let mut attributes: BTreeMap<String, Vec<FacetCount>> = BTreeMap::new();

    for row in rows {
        let kind: String = row.try_get("row_kind")?;
        match kind.as_str() {
            "total" => {
                let raw_total: i64 = row.try_get("facet_count")?;
                total = u64::try_from(raw_total).map_err(|_| Error::InvalidState)?;
            }
            "hit" => {
                let sort_pos: i64 = row.try_get("sort_pos")?;
                let doc_id_raw: i64 = row.try_get("doc_id")?;
                let vis_raw: String = row.try_get("visibility")?;
                let avail_raw: String = row.try_get("availability")?;
                let currency_raw: Option<String> = row.try_get("currency")?;
                let price_cents: Option<i64> = row.try_get("price_cents")?;
                let currency = decode_currency(currency_raw)?;
                if price_cents.is_some() != currency.is_some() {
                    return Err(Error::InvalidState);
                }
                if price_cents.is_some_and(|p| p < 0) {
                    return Err(Error::InvalidState);
                }
                hits_with_pos.push((
                    sort_pos,
                    map_hit(
                        &row,
                        SearchHit {
                            doc_id: parse_positive_u64(doc_id_raw)?,
                            sku: row.try_get("sku")?,
                            title: row.try_get("title")?,
                            visibility: Visibility::parse(&vis_raw)
                                .map_err(|_| Error::InvalidState)?,
                            availability: Availability::parse(&avail_raw)
                                .map_err(|_| Error::InvalidState)?,
                            price_cents,
                            currency,
                            score: row.try_get("score")?,
                            updated_at_ms: row.try_get("updated_at_ms")?,
                        },
                    )?,
                ));
            }
            "category" => categories.push(decode_facet_count(&row)?),
            "tag" => tags.push(decode_facet_count(&row)?),
            "availability" => availability.push(decode_facet_count(&row)?),
            "attribute" => {
                let key: String = row.try_get("facet_key")?;
                attributes
                    .entry(key)
                    .or_default()
                    .push(decode_facet_count(&row)?);
            }
            _ => return Err(Error::InvalidState),
        }
    }

    hits_with_pos.sort_by_key(|(pos, _)| *pos);
    let hits = hits_with_pos.into_iter().map(|(_, hit)| hit).collect();
    sort_facet_counts(&mut categories);
    sort_facet_counts(&mut tags);
    sort_facet_counts(&mut availability);
    for bucket in attributes.values_mut() {
        sort_facet_counts(bucket);
    }

    Ok((
        hits,
        total,
        FacetBuckets {
            categories,
            tags,
            availability,
            attributes,
        },
    ))
}

fn decode_facet_count(row: &sqlx::postgres::PgRow) -> Result<FacetCount, Error> {
    let value: String = row.try_get("facet_value")?;
    let raw_count: i64 = row.try_get("facet_count")?;
    let count = u64::try_from(raw_count).map_err(|_| Error::InvalidState)?;
    Ok(FacetCount { value, count })
}

fn sort_facet_counts(counts: &mut [FacetCount]) {
    counts.sort_by(|a, b| (Reverse(a.count), &a.value).cmp(&(Reverse(b.count), &b.value)));
}

async fn read_extension_status<'e, E>(executor: E) -> Result<ExtensionStatus, Error>
where
    E: Executor<'e, Database = Postgres>,
{
    let rows = sqlx::query(
        "SELECT e.extname, n.nspname
         FROM pg_catalog.pg_extension e
         JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace
         WHERE e.extname IN ('unaccent', 'pg_trgm')",
    )
    .fetch_all(executor)
    .await?;

    let mut status = ExtensionStatus::default();
    for row in rows {
        let name: String = row.try_get("extname")?;
        let schema: String = row.try_get("nspname")?;
        match name.as_str() {
            "unaccent" => status.unaccent_schema = Some(schema),
            "pg_trgm" => status.pg_trgm_schema = Some(schema),
            _ => {}
        }
    }
    Ok(status)
}

fn ensure_no_schema_mismatch(status: &ExtensionStatus, expected: &str) -> Result<(), Error> {
    if status
        .unaccent_schema
        .as_deref()
        .is_some_and(|actual| actual != expected)
        || status
            .pg_trgm_schema
            .as_deref()
            .is_some_and(|actual| actual != expected)
    {
        return Err(Error::ExtensionSchemaMismatch);
    }
    Ok(())
}

fn verify_extensions_in_schema(status: &ExtensionStatus, expected: &str) -> Result<(), Error> {
    ensure_no_schema_mismatch(status, expected)?;
    if status.unaccent_schema.as_deref() != Some(expected)
        || status.pg_trgm_schema.as_deref() != Some(expected)
    {
        return Err(Error::MissingExtension);
    }
    Ok(())
}

async fn validated_and_probed_schema<'a>(
    tx: &mut Tx<'_>,
    extensions: &'a ExtensionConfig,
) -> Result<Option<&'a str>, Error> {
    let Some(schema) = extensions.validated_schema()? else {
        return Ok(None);
    };
    probe_extensions(tx, Some(schema)).await?;
    Ok(Some(schema))
}

async fn insert_attributes(
    tx: &mut Tx<'_>,
    store: i64,
    doc_id: i64,
    keys: &[String],
    values: &[String],
) -> Result<(), Error> {
    if keys.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO baskrel_search.document_attributes (store, doc_id, attr_key, attr_value)
         SELECT $1, $2, k, v
         FROM unnest($3::text[], $4::text[]) AS a(k, v)",
    )
    .bind(store)
    .bind(doc_id)
    .bind(keys)
    .bind(values)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn flatten_attributes(
    attributes: &BTreeMap<String, std::collections::BTreeSet<String>>,
) -> (Vec<String>, Vec<String>) {
    let mut keys = Vec::new();
    let mut values = Vec::new();
    for (key, vals) in attributes {
        for value in vals {
            keys.push(key.clone());
            values.push(value.clone());
        }
    }
    (keys, values)
}

fn upsert_vector_sql(regconfig: &str, ext_schema: Option<&str>, input: &'static str) -> String {
    match ext_schema {
        Some(schema) => format!(
            "pg_catalog.to_tsvector({regconfig}, \"{schema}\".unaccent('\"{schema}\".unaccent'::pg_catalog.regdictionary, {input}))"
        ),
        None => format!("pg_catalog.to_tsvector({regconfig}, {input})"),
    }
}

fn jaccard_overlap_sql() -> &'static str {
    "CASE
        WHEN pg_catalog.cardinality(d.trigrams) = 0 OR pg_catalog.cardinality(p.q_tri) = 0 THEN 0.0::float8
        ELSE COALESCE((
            SELECT pg_catalog.count(*)::float8
                / NULLIF(
                    (pg_catalog.cardinality(d.trigrams) + pg_catalog.cardinality(p.q_tri) - pg_catalog.count(*))::float8,
                    0.0::float8
                )
            FROM pg_catalog.unnest(d.trigrams) AS dt(t)
            WHERE dt.t = ANY(p.q_tri)
        ), 0.0::float8)
    END"
}

fn regconfig_sql(dictionary: &Dictionary) -> Result<String, Error> {
    let name = dictionary.pg_config()?;
    let sql = match name {
        "simple" | "english" | "french" | "spanish" | "german" => {
            format!("'pg_catalog.{name}'::pg_catalog.regconfig")
        }
        custom => format!("'\"{custom}\"'::pg_catalog.regconfig"),
    };
    Ok(sql)
}

fn order_by_sql(sort: SortOrder) -> &'static str {
    match sort {
        SortOrder::Relevance => "score DESC, updated_at_ms DESC, doc_id ASC",
        SortOrder::PriceAsc => "price_cents ASC NULLS LAST, doc_id ASC",
        SortOrder::PriceDesc => "price_cents DESC NULLS LAST, doc_id ASC",
        SortOrder::TitleAsc => "title ASC, doc_id ASC",
        SortOrder::UpdatedDesc => "updated_at_ms DESC, doc_id ASC",
    }
}

fn positive_i64(value: u64) -> Result<i64, Error> {
    if value == 0 {
        return Err(Error::Invalid(baskrel_search::Error::InvalidField));
    }
    i64::try_from(value).map_err(|_| Error::Invalid(baskrel_search::Error::InvalidField))
}

fn parse_positive_u64(value: i64) -> Result<u64, Error> {
    u64::try_from(value)
        .ok()
        .filter(|&v| v > 0)
        .ok_or(Error::InvalidState)
}

fn currency_to_string(code: [u8; 3]) -> String {
    String::from_utf8(code.to_vec()).expect("validated ASCII currency")
}

fn decode_currency(raw: Option<String>) -> Result<Option<[u8; 3]>, Error> {
    let Some(code) = raw else {
        return Ok(None);
    };
    let bytes: [u8; 3] = code
        .as_bytes()
        .try_into()
        .map_err(|_| Error::InvalidState)?;
    if !bytes.iter().all(u8::is_ascii_uppercase) {
        return Err(Error::InvalidState);
    }
    Ok(Some(bytes))
}
