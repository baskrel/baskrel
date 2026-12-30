use crate::{Error, Tx, require_read_committed, to_positive_i64, to_positive_u64};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanupReport {
    pub deleted_ids: Vec<u64>,
    pub retained_referenced: u64,
}

async fn delete_unreferenced_locked(
    tx: &mut Tx<'_>,
    store_i64: i64,
    candidates: &[i64],
) -> Result<Vec<u64>, Error> {
    // Run DELETE + NOT EXISTS in a fresh READ COMMITTED snapshot taken strictly after
    // candidate row locks are held, preventing 23503 FK races with concurrent reserve_usage
    // transactions that committed before LockRows ran.
    let mut deleted_i64: Vec<i64> = sqlx::query_scalar(
        "DELETE FROM baskrel_coupons.rules r
         WHERE r.store = $1
           AND r.coupon_id = ANY($2)
           AND NOT EXISTS (
               SELECT 1 FROM baskrel_coupons.usage_reservations u
               WHERE u.store = $1 AND u.coupon_id = r.coupon_id
           )
         RETURNING r.coupon_id",
    )
    .bind(store_i64)
    .bind(candidates)
    .fetch_all(&mut **tx)
    .await?;

    deleted_i64.sort_unstable();
    deleted_i64.into_iter().map(to_positive_u64).collect()
}

async fn count_referenced_expired_single_use(
    tx: &mut Tx<'_>,
    store_i64: i64,
    cutoff_sec: i64,
) -> Result<u64, Error> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*)
         FROM baskrel_coupons.rules r
         WHERE r.store = $1
           AND r.single_use
           AND r.expires_at IS NOT NULL
           AND r.expires_at <= $2
           AND EXISTS (
               SELECT 1 FROM baskrel_coupons.usage_reservations u
               WHERE u.store = r.store AND u.coupon_id = r.coupon_id
           )",
    )
    .bind(store_i64)
    .bind(cutoff_sec)
    .fetch_one(&mut **tx)
    .await?;
    u64::try_from(count).map_err(|_| Error::Invalid)
}

pub async fn load_expired_cleanup_snapshot(
    tx: &mut Tx<'_>,
    store: u64,
    limit: i64,
) -> Result<(i64, Vec<u64>), Error> {
    if limit <= 0 {
        return Err(Error::Invalid);
    }
    let store_i64 = to_positive_i64(store)?;
    let server_now_sec: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch from clock_timestamp()))::bigint")
            .fetch_one(&mut **tx)
            .await?;
    let ids_i64: Vec<i64> = sqlx::query_scalar(
        "SELECT r.coupon_id
         FROM baskrel_coupons.rules r
         WHERE r.store = $1
           AND r.single_use
           AND r.expires_at IS NOT NULL
           AND r.expires_at <= $2
           AND NOT EXISTS (
               SELECT 1 FROM baskrel_coupons.usage_reservations u
               WHERE u.store = r.store AND u.coupon_id = r.coupon_id
           )
         ORDER BY r.expires_at ASC, r.coupon_id ASC
         LIMIT $3",
    )
    .bind(store_i64)
    .bind(server_now_sec)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?;
    let mut ids = ids_i64
        .into_iter()
        .map(to_positive_u64)
        .collect::<Result<Vec<_>, _>>()?;
    ids.sort_unstable();
    Ok((server_now_sec, ids))
}

pub async fn cleanup_expired_candidates(
    tx: &mut Tx<'_>,
    store: u64,
    cutoff_sec: i64,
    candidate_ids: &[u64],
) -> Result<CleanupReport, Error> {
    require_read_committed(tx).await?;
    if cutoff_sec <= 0 {
        return Err(Error::Invalid);
    }
    let store_i64 = to_positive_i64(store)?;
    let db_now_sec: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch from clock_timestamp()))::bigint")
            .fetch_one(&mut **tx)
            .await?;
    if cutoff_sec > db_now_sec {
        return Err(Error::Invalid);
    }
    let ids_i64: Vec<i64> = candidate_ids
        .iter()
        .copied()
        .map(to_positive_i64)
        .collect::<Result<_, _>>()?;

    let deleted_ids = if ids_i64.is_empty() {
        Vec::new()
    } else {
        let locked: Vec<i64> = sqlx::query_scalar(
            "SELECT r.coupon_id
             FROM baskrel_coupons.rules r
             WHERE r.store = $1
               AND r.single_use
               AND r.expires_at IS NOT NULL
               AND r.expires_at <= $2
               AND r.coupon_id = ANY($3)
               AND NOT EXISTS (
                   SELECT 1 FROM baskrel_coupons.usage_reservations u
                   WHERE u.store = r.store AND u.coupon_id = r.coupon_id
               )
             ORDER BY r.coupon_id ASC
             FOR UPDATE OF r SKIP LOCKED",
        )
        .bind(store_i64)
        .bind(cutoff_sec)
        .bind(&ids_i64)
        .fetch_all(&mut **tx)
        .await?;
        if locked.is_empty() {
            Vec::new()
        } else {
            delete_unreferenced_locked(tx, store_i64, &locked).await?
        }
    };

    let retained_referenced =
        count_referenced_expired_single_use(tx, store_i64, cutoff_sec).await?;

    Ok(CleanupReport {
        deleted_ids,
        retained_referenced,
    })
}

pub async fn cleanup_expired_single_use(
    tx: &mut Tx<'_>,
    store: u64,
    now_sec: i64,
    limit: i64,
) -> Result<CleanupReport, Error> {
    require_read_committed(tx).await?;
    if limit <= 0 {
        return Err(Error::Invalid);
    }
    let store_i64 = to_positive_i64(store)?;

    // Statement 1: acquire FOR UPDATE SKIP LOCKED row locks on unreferenced expired single-use
    // rules so referenced rows never consume LIMIT slots and starve newer unreferenced rows.
    let candidates: Vec<i64> = sqlx::query_scalar(
        "SELECT r.coupon_id
         FROM baskrel_coupons.rules r
         WHERE r.store = $1
           AND r.single_use
           AND r.expires_at IS NOT NULL
           AND r.expires_at <= $2
           AND NOT EXISTS (
               SELECT 1 FROM baskrel_coupons.usage_reservations u
               WHERE u.store = r.store AND u.coupon_id = r.coupon_id
           )
         ORDER BY r.expires_at ASC, r.coupon_id ASC
         LIMIT $3
         FOR UPDATE OF r SKIP LOCKED",
    )
    .bind(store_i64)
    .bind(now_sec)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?;

    let deleted_ids = if candidates.is_empty() {
        Vec::new()
    } else {
        delete_unreferenced_locked(tx, store_i64, &candidates).await?
    };

    let retained_referenced = count_referenced_expired_single_use(tx, store_i64, now_sec).await?;

    Ok(CleanupReport {
        deleted_ids,
        retained_referenced,
    })
}
