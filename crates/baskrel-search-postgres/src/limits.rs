use std::time::Duration;
use tokio::time::Instant;

use super::{Error, SearchPool, Tx};

// Two-key advisory namespace "BSKL". Zero protects the policy, positive keys are slots.
const SEARCH: i32 = i32::from_be_bytes(*b"BSKL");
const ADMISSION_MS: i32 = 300;

/// One committed policy per store database, initially two searches and 250 ms.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SearchLimits {
    pub max_concurrent: u32,
    pub statement_timeout_ms: u32,
    pub revision: i64,
}

/// Read the database policy. A missing row is an error, never a fallback to defaults.
pub async fn search_limits(tx: &mut Tx<'_>) -> Result<SearchLimits, Error> {
    let (cap, timeout, revision): (i32, i32, i64) = sqlx::query_as(
        "SELECT max_concurrent, statement_timeout_ms, revision FROM baskrel_search.search_limits",
    )
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::InvalidState)?;
    Ok(SearchLimits {
        max_concurrent: cap.try_into().map_err(|_| Error::InvalidState)?,
        statement_timeout_ms: timeout.try_into().map_err(|_| Error::InvalidState)?,
        revision,
    })
}

/// Replace both limits if the administrator's observed revision still matches.
///
/// Authorize the administrator in the host and reserve UPDATE for its dedicated
/// database role. Never write startup settings from an ordinary worker.
/// Use a separate READ COMMITTED transaction and roll back on any error.
/// The exclusive lock waits at most 300 ms for admitted transactions to drain.
pub async fn set_search_limits(
    tx: &mut Tx<'_>,
    expected: i64,
    max_concurrent: u32,
    statement_timeout_ms: u32,
) -> Result<SearchLimits, Error> {
    let cap = positive_limit(max_concurrent)?;
    let timeout = positive_limit(statement_timeout_ms)?;
    with_budget(tx, None, async |tx, _, _| {
        // PostgreSQL can upgrade its own shared lock without waiting for itself.
        if owns_slot(tx, i32::MAX).await? {
            return Err(Error::Busy);
        }
        sqlx::query("SELECT pg_catalog.pg_advisory_xact_lock($1, 0)")
            .bind(SEARCH)
            .execute(&mut **tx)
            .await?;

        let revision = sqlx::query_scalar(
            "UPDATE baskrel_search.search_limits
             SET max_concurrent = $1, statement_timeout_ms = $2, revision = revision + 1
             WHERE revision = $3 RETURNING revision",
        )
        .bind(cap)
        .bind(timeout)
        .bind(expected)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Conflict)?;
        Ok(SearchLimits {
            max_concurrent,
            statement_timeout_ms,
            revision,
        })
    })
    .await
}

fn positive_limit(value: u32) -> Result<i32, Error> {
    i32::try_from(value)
        .ok()
        .filter(|&v| v > 0)
        .ok_or(Error::Invalid(baskrel_search::Error::InvalidField))
}

fn classify_timeout(error: sqlx::Error) -> Error {
    match error
        .as_database_error()
        .and_then(|db| db.code())
        .as_deref()
    {
        Some("57014" | "55P03") => Error::Timeout,
        _ => Error::Database(error),
    }
}

async fn with_budget<T>(
    tx: &mut Tx<'_>,
    deadline: Option<Instant>,
    work: impl AsyncFnOnce(&mut Tx<'_>, i32, i32) -> Result<T, Error>,
) -> Result<T, Error> {
    let original: i32 = sqlx::query_scalar(
        "SELECT setting::int FROM pg_catalog.pg_settings
         WHERE name = 'statement_timeout'
           AND pg_catalog.current_setting('transaction_isolation') = 'read committed'",
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(classify_timeout)?
    .ok_or(Error::InvalidState)?;
    let admission = limit_timeout(original, ADMISSION_MS, deadline)?;
    if admission != original {
        set_timeout(tx, admission).await?;
    }
    let result = work(tx, original, admission)
        .await
        .map_err(|err| match err {
            Error::Database(db) => classify_timeout(db),
            _ => err,
        })?;
    set_timeout(tx, original).await?;
    Ok(result)
}

fn limit_timeout(original: i32, policy: i32, deadline: Option<Instant>) -> Result<i32, Error> {
    let ms = if original == 0 {
        policy
    } else {
        original.min(policy)
    };
    let Some(deadline) = deadline else {
        return Ok(ms);
    };
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .as_millis();
    // A zero PostgreSQL timeout disables cancellation.
    if remaining == 0 {
        return Err(Error::Timeout);
    }
    Ok(remaining.min(ms as u128) as i32)
}

async fn set_timeout(tx: &mut Tx<'_>, ms: i32) -> Result<(), Error> {
    sqlx::query("SELECT pg_catalog.set_config('statement_timeout', $1, true)")
        .bind(ms.to_string())
        .execute(&mut **tx)
        .await
        .map_err(classify_timeout)?;
    Ok(())
}

async fn refresh_timeout(
    tx: &mut Tx<'_>,
    current: &mut i32,
    deadline: Option<Instant>,
) -> Result<(), Error> {
    let remaining = limit_timeout(0, *current, deadline)?;
    if remaining < *current {
        set_timeout(tx, remaining).await?;
        *current = remaining;
    }
    Ok(())
}

pub(super) async fn with_admission<T>(
    tx: &mut Tx<'_>,
    managed: Option<(Instant, &SearchPool)>,
    extensions: Option<&str>,
    work: impl AsyncFnOnce(&mut Tx<'_>) -> Result<T, Error>,
) -> Result<T, Error> {
    let deadline = managed.map(|(deadline, _)| deadline);
    with_budget(tx, deadline, async |tx, original, admission| {
        let limits = admit(tx, admission, managed).await?;
        let ms = limits.statement_timeout_ms as i32;
        let mut timeout = limit_timeout(original, ms, deadline)?;
        set_timeout(tx, timeout).await?;
        if let Some(schema) = extensions {
            super::probe_extensions(tx, Some(schema)).await?;
            refresh_timeout(tx, &mut timeout, deadline).await?;
        }
        work(tx).await
    })
    .await
}

async fn admit(
    tx: &mut Tx<'_>,
    mut timeout: i32,
    managed: Option<(Instant, &SearchPool)>,
) -> Result<SearchLimits, Error> {
    let deadline = managed.map(|(deadline, _)| deadline);
    let probe_deadline =
        deadline.unwrap_or_else(|| Instant::now() + Duration::from_millis(ADMISSION_MS as u64));
    let (stable, capacity): (bool, i32) = sqlx::query_as(
        "SELECT pg_catalog.pg_try_advisory_xact_lock_shared($1, 0),
                pg_catalog.current_setting('max_connections')::int",
    )
    .bind(SEARCH)
    .fetch_one(&mut **tx)
    .await?;
    if !stable {
        return Err(Error::Busy);
    }

    // Read the policy in a fresh snapshot after taking the shared lock.
    refresh_timeout(tx, &mut timeout, deadline).await?;
    let limits = search_limits(tx).await?;
    let cap = capacity.min(limits.max_concurrent as i32);
    // The shared policy lock prevents an older observation racing a newer revision.
    if let Some((_, pool)) = managed {
        pool.observe_cap(cap as usize);
    }
    refresh_timeout(tx, &mut timeout, deadline).await?;
    if owns_slot(tx, cap).await? {
        return Ok(limits);
    }

    for slot in 1..=cap {
        refresh_timeout(tx, &mut timeout, deadline).await?;
        if Instant::now() >= probe_deadline {
            return Err(Error::Timeout);
        }
        let acquired: bool =
            sqlx::query_scalar("SELECT pg_catalog.pg_try_advisory_xact_lock($1, $2)")
                .bind(SEARCH)
                .bind(slot)
                .fetch_one(&mut **tx)
                .await?;
        if acquired {
            return Ok(limits);
        }
    }
    Err(Error::Busy)
}

async fn owns_slot(tx: &mut Tx<'_>, cap: i32) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM pg_catalog.pg_locks
            WHERE locktype = 'advisory' AND pid = pg_catalog.pg_backend_pid()
              AND database = (SELECT oid FROM pg_catalog.pg_database
                              WHERE datname = pg_catalog.current_database())
              AND classid = $1::int::oid AND objsubid = 2 AND objid BETWEEN 1 AND $2::int::oid
              AND mode = 'ExclusiveLock' AND granted
        )",
    )
    .bind(SEARCH)
    .bind(cap)
    .fetch_one(&mut **tx)
    .await?)
}
