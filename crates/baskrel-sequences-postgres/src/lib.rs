//! Transactional sequential document numbering in PostgreSQL.
//!
//! Callers run `initialize` and `allocate` inside a `READ COMMITTED` transaction
//! so concurrent allocations serialize on the counter row and exact `request_key`
//! retries observe committed allocations cleanly.
#![forbid(unsafe_code)]

use std::fmt;

use sqlx::{PgConnection, Postgres, Transaction};

mod format;
pub use format::format_number;

const MAX_SEQUENCE_NAME_BYTES: usize = 128;
const MAX_REQUEST_KEY_BYTES: usize = 256;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Invalid,
    Conflict,
    NotFound,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(err) => write!(f, "database error: {err}"),
            Self::Invalid => write!(f, "invalid sequence argument or transaction state"),
            Self::Conflict => write!(f, "sequence configuration conflict"),
            Self::NotFound => write!(f, "sequence not found"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(err) => Some(err),
            Self::Invalid | Self::Conflict | Self::NotFound => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceConfig {
    pub prefix: String,
    pub min_width: u8,
    pub start_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allocation {
    pub value: i64,
    pub formatted: String,
    pub replayed: bool,
}

/// Apply this crate's embedded migrations independently of the host ledger.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_sequences_migrations")
        .run(db)
        .await
}

fn validate_identifier(value: &str, max_bytes: usize) -> Result<(), Error> {
    if value.is_empty()
        || value.len() > max_bytes
        || value.trim().is_empty()
        || value.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    Ok(())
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

/// Initialize a store-scoped named sequence inside a `READ COMMITTED` transaction.
///
/// Returns `Ok(true)` when newly created, `Ok(false)` on an exact configuration replay
/// (even after allocations have advanced `next_value`), and `Err(Error::Conflict)` if the
/// sequence already exists with a different `prefix`, `min_width`, or `start_at`.
pub async fn initialize(
    tx: &mut Transaction<'_, Postgres>,
    store_id: i64,
    sequence_name: &str,
    config: &SequenceConfig,
) -> Result<bool, Error> {
    if store_id <= 0 || config.start_at.checked_add(1).is_none() {
        return Err(Error::Invalid);
    }
    validate_identifier(sequence_name, MAX_SEQUENCE_NAME_BYTES)?;
    format_number(&config.prefix, config.min_width, config.start_at)?;
    ensure_read_committed(tx).await?;

    let inserted = sqlx::query(
        "INSERT INTO baskrel_sequences.counters
         (store_id, sequence_name, prefix, min_width, start_at, next_value)
         VALUES ($1, $2, $3, $4, $5, $5)
         ON CONFLICT (store_id, sequence_name) DO NOTHING",
    )
    .bind(store_id)
    .bind(sequence_name)
    .bind(&config.prefix)
    .bind(i16::from(config.min_width))
    .bind(config.start_at)
    .execute(&mut **tx)
    .await?;

    if inserted.rows_affected() == 1 {
        return Ok(true);
    }

    let existing: Option<(String, i16, i64)> = sqlx::query_as(
        "SELECT prefix, min_width, start_at
         FROM baskrel_sequences.counters
         WHERE store_id = $1 AND sequence_name = $2",
    )
    .bind(store_id)
    .bind(sequence_name)
    .fetch_optional(&mut **tx)
    .await?;

    match existing {
        Some((prefix, min_width, start_at))
            if prefix == config.prefix
                && min_width == i16::from(config.min_width)
                && start_at == config.start_at =>
        {
            Ok(false)
        }
        _ => Err(Error::Conflict),
    }
}

/// Allocate the next sequential number for `(store_id, sequence_name)` idempotently by `request_key`.
///
/// Locks the counter row `FOR UPDATE` before checking `allocations` so retries and parallel
/// transactions serialize cleanly under `READ COMMITTED`.
pub async fn allocate(
    tx: &mut Transaction<'_, Postgres>,
    store_id: i64,
    sequence_name: &str,
    request_key: &str,
) -> Result<Allocation, Error> {
    if store_id <= 0 {
        return Err(Error::Invalid);
    }
    validate_identifier(sequence_name, MAX_SEQUENCE_NAME_BYTES)?;
    validate_identifier(request_key, MAX_REQUEST_KEY_BYTES)?;
    ensure_read_committed(tx).await?;

    let counter: Option<(i64, String, i16)> = sqlx::query_as(
        "SELECT next_value, prefix, min_width
         FROM baskrel_sequences.counters
         WHERE store_id = $1 AND sequence_name = $2
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(sequence_name)
    .fetch_optional(&mut **tx)
    .await?;

    let Some((next_value, prefix, min_width)) = counter else {
        return Err(Error::NotFound);
    };

    let existing: Option<(i64, String)> = sqlx::query_as(
        "SELECT allocated_value, formatted
         FROM baskrel_sequences.allocations
         WHERE store_id = $1 AND sequence_name = $2 AND request_key = $3",
    )
    .bind(store_id)
    .bind(sequence_name)
    .bind(request_key)
    .fetch_optional(&mut **tx)
    .await?;

    if let Some((value, formatted)) = existing {
        return Ok(Allocation {
            value,
            formatted,
            replayed: true,
        });
    }

    let min_width = u8::try_from(min_width).map_err(|_| Error::Invalid)?;
    let formatted = format_number(&prefix, min_width, next_value)?;
    let updated_next = next_value.checked_add(1).ok_or(Error::Invalid)?;

    sqlx::query(
        "UPDATE baskrel_sequences.counters
         SET next_value = $3
         WHERE store_id = $1 AND sequence_name = $2",
    )
    .bind(store_id)
    .bind(sequence_name)
    .bind(updated_next)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO baskrel_sequences.allocations
         (store_id, sequence_name, request_key, allocated_value, formatted)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(store_id)
    .bind(sequence_name)
    .bind(request_key)
    .bind(next_value)
    .bind(&formatted)
    .execute(&mut **tx)
    .await?;

    Ok(Allocation {
        value: next_value,
        formatted,
        replayed: false,
    })
}
