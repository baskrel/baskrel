//! Shared limits. Call only under the ceremony clock lock.
use super::{Error, Tx};

const ACTIVE_PER_STORE: i64 = 512;
const ACTIVE_PER_PERSON: i64 = 8;
const ISSUED_PER_STORE: i64 = 600;
const ISSUED_PER_PERSON: i32 = 30;

pub(super) async fn reserve(
    tx: &mut Tx<'_>,
    store: i64,
    person: i64,
    now: i64,
) -> Result<(), Error> {
    sweep(tx, store, now).await?;
    let (active, mine, issued, issued_to_me): (i64, i64, i64, i32) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM baskrel_passkeys.ceremonies WHERE store=$1),
            (SELECT count(*) FROM baskrel_passkeys.ceremonies WHERE store=$1 AND person=$2),
            (SELECT coalesce(sum(issued),0) FROM baskrel_passkeys.issuance_counts WHERE store=$1),
            coalesce((SELECT issued FROM baskrel_passkeys.issuance_counts WHERE store=$1 AND person=$2), 0)",
    )
    .bind(store)
    .bind(person)
    .fetch_one(&mut **tx)
    .await?;

    if active >= ACTIVE_PER_STORE
        || mine >= ACTIVE_PER_PERSON
        || issued >= ISSUED_PER_STORE
        || issued_to_me >= ISSUED_PER_PERSON
    {
        return Err(Error::Capacity);
    }

    sqlx::query(
        "INSERT INTO baskrel_passkeys.issuance_counts(store, person, minute, issued)
         VALUES ($1, $2, $3, $4) ON CONFLICT (store, person) DO UPDATE SET issued=excluded.issued",
    )
    .bind(store)
    .bind(person)
    .bind(now.div_euclid(60_000))
    .bind(issued_to_me + 1)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn sweep(tx: &mut Tx<'_>, store: i64, now: i64) -> Result<u64, Error> {
    sqlx::query("DELETE FROM baskrel_passkeys.issuance_counts WHERE store=$1 AND minute < $2")
        .bind(store)
        .bind(now.div_euclid(60_000))
        .execute(&mut **tx)
        .await?;
    Ok(
        sqlx::query("DELETE FROM baskrel_passkeys.ceremonies WHERE store=$1 AND expires_ms <= $2")
            .bind(store)
            .bind(now)
            .execute(&mut **tx)
            .await?
            .rows_affected(),
    )
}
