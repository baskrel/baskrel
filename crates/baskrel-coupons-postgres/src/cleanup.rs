use crate::{Error, Tx, require_read_committed, to_positive_i64, to_positive_u64};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanupReport {
    pub deleted_ids: Vec<u64>,
    pub retained_referenced: u64,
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

    // Statement 1: acquire FOR UPDATE SKIP LOCKED row locks on expired single-use rules.
    let candidates: Vec<i64> = sqlx::query_scalar(
        "SELECT r.coupon_id
         FROM baskrel_coupons.rules r
         WHERE r.store = $1
           AND r.single_use
           AND r.expires_at IS NOT NULL
           AND r.expires_at <= $2
         ORDER BY r.expires_at ASC, r.coupon_id ASC
         LIMIT $3
         FOR UPDATE OF r SKIP LOCKED",
    )
    .bind(store_i64)
    .bind(now_sec)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?;

    if candidates.is_empty() {
        return Ok(CleanupReport {
            deleted_ids: Vec::new(),
            retained_referenced: 0,
        });
    }

    // Statement 2: run DELETE + NOT EXISTS in a fresh READ COMMITTED snapshot taken
    // strictly after all candidate row locks are held, preventing 23503 FK races with
    // concurrent reserve_usage transactions that committed before LockRows ran.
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
    .bind(&candidates)
    .fetch_all(&mut **tx)
    .await?;

    deleted_i64.sort_unstable();
    let retained_referenced = u64::try_from(candidates.len().saturating_sub(deleted_i64.len()))
        .map_err(|_| Error::Invalid)?;
    let deleted_ids = deleted_i64
        .into_iter()
        .map(to_positive_u64)
        .collect::<Result<Vec<_>, _>>()?;

    Ok(CleanupReport {
        deleted_ids,
        retained_referenced,
    })
}
