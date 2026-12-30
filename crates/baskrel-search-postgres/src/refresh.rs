use crate::projection::{advance, refresh_offers, replace};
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
        lock_context(tx, &context, false).await?;
        let product = parse_positive_u64(product)?;
        if !lock_product(tx, &context, product, false).await? {
            continue;
        }
        let (generation, transaction) = next_generation(tx, &context, product).await?;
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
async fn next_generation(
    tx: &mut Tx<'_>,
    context: &Context,
    product: u64,
) -> Result<(u64, String), Error> {
    let (generation, transaction): (i64, String) = sqlx::query_as(
        "SELECT coalesce(max(generation),0)+1, pg_current_xact_id()::text
         FROM baskrel_search.product_generations
         WHERE (store,channel,currency,product)=($1,$2,$3,$4)",
    )
    .bind(positive_i64(context.store)?)
    .bind(&context.channel)
    .bind(currency_to_string(context.currency))
    .bind(positive_i64(product)?)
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
        let (live, staging, _) = builds(tx, p.context()).await?;
        if !matches!(advance(tx, p, None).await?, UpsertOutcome::Applied { .. }) {
            return Err(Error::InvalidState);
        }
        refresh_offers(tx, p, live, &variants).await?;
        if let Some(build) = staging {
            let ctx = p.context();
            // A stock update can arrive before the first publication. Only an
            // actual withdrawal forbids backfilling that unseen product.
            let backfill: bool = sqlx::query_scalar(
                "SELECT NOT withdrawn AND NOT EXISTS (
                    SELECT FROM baskrel_search.product_revisions
                    WHERE (store,channel,currency,build,product)=($1,$2,$3,$4,$5))
                 FROM baskrel_search.product_generations
                 WHERE (store,channel,currency,product)=($1,$2,$3,$5)",
            )
            .bind(positive_i64(ctx.store)?)
            .bind(&ctx.channel)
            .bind(currency_to_string(ctx.currency))
            .bind(build)
            .bind(positive_i64(p.product())?)
            .fetch_one(&mut **tx)
            .await?;
            if backfill {
                replace(tx, build, p, &dict, ext).await?;
            } else {
                refresh_offers(tx, p, build, &variants).await?;
            }
        }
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

// Protect even a context's first registration. Publication takes this before the product lock.
async fn lock_context(tx: &mut Tx<'_>, ctx: &Context, exclusive: bool) -> Result<(), Error> {
    ctx.validate()?;
    let sql = if exclusive {
        "SELECT pg_advisory_xact_lock(hashtextextended($1,762))"
    } else {
        "SELECT pg_advisory_xact_lock_shared(hashtextextended($1,762))"
    };
    sqlx::query(sql)
        .bind(format!(
            "search:{}:{}:{}",
            ctx.store,
            ctx.channel,
            currency_to_string(ctx.currency)
        ))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(super) async fn builds(
    tx: &mut Tx<'_>,
    ctx: &Context,
) -> Result<(i64, Option<i64>, bool), Error> {
    lock_context(tx, ctx, false).await?;
    Ok(sqlx::query_as(
        "SELECT live,staging,scan_complete FROM baskrel_search.search_builds
         WHERE (store,channel,currency)=($1,$2,$3)",
    )
    .bind(positive_i64(ctx.store)?)
    .bind(&ctx.channel)
    .bind(currency_to_string(ctx.currency))
    .fetch_optional(&mut **tx)
    .await?
    .unwrap_or((1, None, false)))
}

/// Register one shadow build for this context. Commit before scanning.
pub async fn begin_build(tx: &mut Tx<'_>, ctx: &Context) -> Result<i64, Error> {
    lock_context(tx, ctx, true).await?;
    sqlx::query_scalar(
        "INSERT INTO baskrel_search.search_builds AS b (store,channel,currency,staging)
         VALUES ($1,$2,$3,2)
         ON CONFLICT (store,channel,currency) DO UPDATE SET staging=b.live+1
         WHERE b.staging IS NULL RETURNING staging",
    )
    .bind(positive_i64(ctx.store)?)
    .bind(&ctx.channel)
    .bind(currency_to_string(ctx.currency))
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Conflict)
}

/// Lock before rereading this product's authoritative state in this transaction.
/// Use the returned generation for the projection passed to [stage].
pub async fn lock_for_stage(
    tx: &mut Tx<'_>,
    ctx: &Context,
    build: i64,
    product: u64,
) -> Result<u64, Error> {
    let state = scan_state(tx, ctx, build, product).await?;
    parse_positive_u64(state.map_or(1, |(generation, _)| generation))
}

async fn scan_state(
    tx: &mut Tx<'_>,
    ctx: &Context,
    build: i64,
    product: u64,
) -> Result<Option<(i64, bool)>, Error> {
    let (_, staging, complete) = builds(tx, ctx).await?;
    if staging != Some(build) || complete {
        return Err(Error::Conflict);
    }
    lock_product(tx, ctx, product, true).await?;
    Ok(sqlx::query_as(
        "SELECT generation,withdrawn FROM baskrel_search.product_generations
         WHERE (store,channel,currency,product)=($1,$2,$3,$4)",
    )
    .bind(positive_i64(ctx.store)?)
    .bind(&ctx.channel)
    .bind(currency_to_string(ctx.currency))
    .bind(positive_i64(product)?)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Backfill one locked product. Reject obsolete scans and never restore a withdrawal.
pub async fn stage(
    tx: &mut Tx<'_>,
    build: i64,
    p: &Projection,
    dict: Dictionary,
    ext: &ExtensionConfig,
) -> Result<(), Error> {
    match scan_state(tx, p.context(), build, p.product()).await? {
        Some((generation, withdrawn))
            if generation == positive_i64(p.generation())?
                && (!withdrawn || p.offers().is_empty()) => {}
        None if p.generation() == 1 => {
            advance(tx, p, Some(p.offers().is_empty())).await?;
        }
        _ => return Err(Error::Conflict),
    }
    replace(tx, build, p, &dict, ext).await
}

/// Record the authorized host's verification of the full scan, counts and pages.
/// This marker does not perform that verification.
pub async fn complete_scan(tx: &mut Tx<'_>, ctx: &Context, build: i64) -> Result<(), Error> {
    lock_context(tx, ctx, true).await?;
    let result = sqlx::query(
        "UPDATE baskrel_search.search_builds SET scan_complete=true
         WHERE (store,channel,currency,staging)=($1,$2,$3,$4)",
    )
    .bind(positive_i64(ctx.store)?)
    .bind(&ctx.channel)
    .bind(currency_to_string(ctx.currency))
    .bind(build)
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// Switch only the verified staging build with no committed work outstanding.
pub async fn activate(
    tx: &mut Tx<'_>,
    ctx: &Context,
    expected_live: i64,
    build: i64,
) -> Result<(), Error> {
    lock_context(tx, ctx, true).await?;
    let result = sqlx::query(
        "UPDATE baskrel_search.search_builds SET live=staging,staging=NULL,scan_complete=false
         WHERE (store,channel,currency,live,staging)=($1,$2,$3,$4,$5) AND scan_complete
           AND NOT EXISTS (SELECT FROM baskrel_search.refresh_work
                           WHERE (store,channel,currency)=($1,$2,$3))",
    )
    .bind(positive_i64(ctx.store)?)
    .bind(&ctx.channel)
    .bind(currency_to_string(ctx.currency))
    .bind(expected_live)
    .bind(build)
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// Delete up to `limit` obsolete products (including their offers, groups and revisions).
pub async fn retire(tx: &mut Tx<'_>, ctx: &Context, build: i64, limit: u16) -> Result<u64, Error> {
    let (live, _, _) = builds(tx, ctx).await?;
    if build <= 0 || build >= live {
        return Err(Error::Conflict);
    }
    Ok(sqlx::query(
        "WITH batch AS (
            SELECT product FROM baskrel_search.product_revisions
            WHERE (store,channel,currency,build)=($1,$2,$3,$4)
            ORDER BY product LIMIT $5 FOR UPDATE SKIP LOCKED
         ), removed AS (
            DELETE FROM baskrel_search.products USING batch
            WHERE (store,channel,currency,build)=($1,$2,$3,$4)
              AND products.product=batch.product
         )
         DELETE FROM baskrel_search.product_revisions USING batch
         WHERE (store,channel,currency,build)=($1,$2,$3,$4)
           AND product_revisions.product=batch.product",
    )
    .bind(positive_i64(ctx.store)?)
    .bind(&ctx.channel)
    .bind(currency_to_string(ctx.currency))
    .bind(build)
    .bind(i64::from(limit))
    .execute(&mut **tx)
    .await?
    .rows_affected())
}

/// Return committed pending event count and oldest event timestamp in Unix milliseconds.
pub async fn freshness(tx: &mut Tx<'_>, ctx: &Context) -> Result<(i64, Option<i64>), Error> {
    ctx.validate()?;
    Ok(sqlx::query_as(
        "SELECT count(*),min(created_at_ms) FROM baskrel_search.refresh_work
         WHERE (store,channel,currency)=($1,$2,$3)",
    )
    .bind(positive_i64(ctx.store)?)
    .bind(&ctx.channel)
    .bind(currency_to_string(ctx.currency))
    .fetch_one(&mut **tx)
    .await?)
}
