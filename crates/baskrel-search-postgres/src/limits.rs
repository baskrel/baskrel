use super::{Error, Tx};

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
pub async fn set_search_limits(
    tx: &mut Tx<'_>,
    expected: i64,
    max_concurrent: u32,
    statement_timeout_ms: u32,
) -> Result<SearchLimits, Error> {
    let revision = sqlx::query_scalar(
        "UPDATE baskrel_search.search_limits
         SET max_concurrent = $1, statement_timeout_ms = $2, revision = revision + 1
         WHERE revision = $3 RETURNING revision",
    )
    .bind(positive_limit(max_concurrent)?)
    .bind(positive_limit(statement_timeout_ms)?)
    .bind(expected)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Conflict)?;
    Ok(SearchLimits {
        max_concurrent,
        statement_timeout_ms,
        revision,
    })
}

fn positive_limit(value: u32) -> Result<i32, Error> {
    i32::try_from(value)
        .ok()
        .filter(|&v| v > 0)
        .ok_or(Error::Invalid(baskrel_search::Error::InvalidField))
}
