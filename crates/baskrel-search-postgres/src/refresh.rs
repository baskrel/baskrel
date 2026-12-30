use crate::projection::{LIVE_BUILD, refresh_offers};
use crate::{
    Error, ExtensionConfig, Tx, UpsertOutcome, currency_to_string, decode_currency,
    parse_positive_u64, positive_i64, publish,
};
use baskrel_search::{
    Dictionary,
    catalogue::{Context, Projection},
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change {
    /// Recompile shared terms and all public winning groups.
    Rebuild,
    /// Suppress the entire product until its public projection is rebuilt.
    Withdraw,
    /// A variant's price or availability changed.
    Offer(u64),
}

#[derive(Debug)]
pub struct Work {
    pub context: Context,
    pub product: u64,
    pub events: Vec<(i64, Change)>,
    pub generation: u64,
    // Bind the public fields to the exact locked rows and transaction.
    transaction: String,
    claimed_ids: Vec<i64>,
    claimed_generation: u64,
}

fn decode_change(withdrawal: bool, variant: Option<i64>) -> Result<Change, Error> {
    Ok(if withdrawal {
        Change::Withdraw
    } else if let Some(id) = variant {
        Change::Offer(parse_positive_u64(id)?)
    } else {
        Change::Rebuild
    })
}

/// Append one affected key in the same transaction as the source change.
pub async fn enqueue(
    tx: &mut Tx<'_>,
    ctx: &Context,
    product: u64,
    change: Change,
) -> Result<(), Error> {
    ctx.validate()?;
    let variant = match change {
        Change::Offer(id) => Some(positive_i64(id)?),
        _ => None,
    };
    sqlx::query(
        "INSERT INTO baskrel_search.refresh_work (store,channel,currency,product,withdrawal,variant)
         VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(positive_i64(ctx.store)?)
    .bind(&ctx.channel)
    .bind(currency_to_string(ctx.currency))
    .bind(positive_i64(product)?)
    .bind(change == Change::Withdraw)
    .bind(variant)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// Serialize even the first publication, when there is no revision row to lock.
pub(super) async fn lock_product(
    tx: &mut Tx<'_>,
    ctx: &Context,
    product: u64,
    wait: bool,
) -> Result<bool, Error> {
    let key = format!(
        "search:{}:{}:{}:{product}",
        ctx.store,
        ctx.channel,
        currency_to_string(ctx.currency)
    );
    let sql = if wait {
        "SELECT true FROM pg_advisory_xact_lock(hashtextextended($1, 761))"
    } else {
        "SELECT pg_try_advisory_xact_lock(hashtextextended($1, 761))"
    };
    Ok(sqlx::query_scalar(sql)
        .bind(key)
        .fetch_one(&mut **tx)
        .await?)
}

/// Claim at most `limit` events on a bounded maintenance pool. Reread the source
/// after this call and finish each returned product in this READ COMMITTED transaction.
pub async fn claim(tx: &mut Tx<'_>, limit: u16) -> Result<Vec<Work>, Error> {
    let rows = sqlx::query_as::<_, (i64, String, String, i64, i64, bool, Option<i64>)>(
        "SELECT store,channel,currency,product,id,withdrawal,variant
         FROM baskrel_search.refresh_work ORDER BY id LIMIT $1 FOR UPDATE SKIP LOCKED",
    )
    .bind(i64::from(limit))
    .fetch_all(&mut **tx)
    .await?;
    let mut grouped = BTreeMap::new();
    for (store, channel, currency, product, id, withdrawal, variant) in rows {
        let change = decode_change(withdrawal, variant)?;
        grouped
            .entry((store, channel, currency, product))
            .or_insert_with(Vec::new)
            .push((id, change));
    }
    let mut result = Vec::new();
    for ((store, channel, currency, product), events) in grouped {
        let context = Context {
            store: parse_positive_u64(store)?,
            channel,
            currency: decode_currency(Some(currency))?.ok_or(Error::InvalidState)?,
        };
        context.validate()?;
        let product = parse_positive_u64(product)?;
        if !lock_product(tx, &context, product, false).await? {
            continue;
        }
        let (generation, transaction) = next_generation(tx, &context, product, LIVE_BUILD).await?;
        result.push(Work {
            context,
            product,
            claimed_ids: events.iter().map(|&(id, _)| id).collect(),
            claimed_generation: generation,
            transaction,
            events,
            generation,
        });
    }
    Ok(result)
}

// Read in a new statement after obtaining the product lock.
pub(super) async fn next_generation(
    tx: &mut Tx<'_>,
    context: &Context,
    product: u64,
    build: i64,
) -> Result<(u64, String), Error> {
    let (generation, transaction): (i64, String) = sqlx::query_as(
        "SELECT coalesce(max(generation),0)+1, pg_current_xact_id()::text
         FROM baskrel_search.product_revisions
         WHERE (store,channel,currency,product,build)=($1,$2,$3,$4,$5)",
    )
    .bind(positive_i64(context.store)?)
    .bind(&context.channel)
    .bind(currency_to_string(context.currency))
    .bind(positive_i64(product)?)
    .bind(build)
    .fetch_one(&mut **tx)
    .await?;
    Ok((parse_positive_u64(generation)?, transaction))
}

/// Publish the authoritative reread and acknowledge only the claimed events.
/// Roll back the entire batch on any error.
pub async fn finish(
    tx: &mut Tx<'_>,
    work: &Work,
    p: &Projection,
    dict: Dictionary,
    ext: &ExtensionConfig,
) -> Result<(), Error> {
    validate_claim(tx, work, p).await?;
    let variants: Option<BTreeSet<_>> = work
        .events
        .iter()
        .map(|&(_, change)| match change {
            Change::Offer(variant) => Some(variant),
            _ => None,
        })
        .collect();
    if let Some(variants) = variants {
        refresh_offers(tx, p, LIVE_BUILD, &variants).await?;
    } else if !matches!(
        publish(tx, p, dict, ext).await?,
        UpsertOutcome::Applied { .. }
    ) {
        return Err(Error::InvalidState);
    }
    sqlx::query("DELETE FROM baskrel_search.refresh_work WHERE id=ANY($1)")
        .bind(&work.claimed_ids)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn validate_claim(tx: &mut Tx<'_>, work: &Work, p: &Projection) -> Result<(), Error> {
    if p.context() != &work.context
        || p.product() != work.product
        || p.generation() != work.generation
        || work.generation != work.claimed_generation
        || work.events.len() != work.claimed_ids.len()
    {
        return Err(Error::InvalidState);
    }
    let claimed = sqlx::query_as::<_, (i64, bool, Option<i64>)>(
        "SELECT id,withdrawal,variant FROM baskrel_search.refresh_work
         WHERE id=ANY($1) AND (store,channel,currency,product)=($2,$3,$4,$5)
           AND pg_current_xact_id()::text=$6 ORDER BY id",
    )
    .bind(&work.claimed_ids)
    .bind(positive_i64(work.context.store)?)
    .bind(&work.context.channel)
    .bind(currency_to_string(work.context.currency))
    .bind(positive_i64(work.product)?)
    .bind(&work.transaction)
    .fetch_all(&mut **tx)
    .await?;
    if claimed.len() != work.events.len() {
        return Err(Error::InvalidState);
    }
    for ((id, withdrawal, variant), event) in claimed.into_iter().zip(&work.events) {
        if (id, decode_change(withdrawal, variant)?) != *event {
            return Err(Error::InvalidState);
        }
    }
    Ok(())
}
