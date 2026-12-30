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

    let candidates: Vec<(i64, bool)> = sqlx::query_as(
        "WITH candidates AS (
             SELECT r.coupon_id
             FROM baskrel_coupons.rules r
             WHERE r.store = $1
               AND r.single_use
               AND r.expires_at IS NOT NULL
               AND r.expires_at <= $2
             ORDER BY r.expires_at ASC, r.coupon_id ASC
             LIMIT $3
             FOR UPDATE OF r SKIP LOCKED
         )
         SELECT c.coupon_id,
                EXISTS (
                    SELECT 1 FROM baskrel_coupons.usage_reservations u
                    WHERE u.store = $1 AND u.coupon_id = c.coupon_id
                ) AS referenced
         FROM candidates c
         ORDER BY c.coupon_id ASC",
    )
    .bind(store_i64)
    .bind(now_sec)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?;

    let mut to_delete_i64 = Vec::new();
    let mut deleted_ids = Vec::new();
    let mut retained_referenced = 0_u64;
    for (coupon_id, referenced) in candidates {
        if referenced {
            retained_referenced = retained_referenced.saturating_add(1);
        } else {
            deleted_ids.push(to_positive_u64(coupon_id)?);
            to_delete_i64.push(coupon_id);
        }
    }

    if !to_delete_i64.is_empty() {
        sqlx::query("DELETE FROM baskrel_coupons.rules WHERE store = $1 AND coupon_id = ANY($2)")
            .bind(store_i64)
            .bind(&to_delete_i64)
            .execute(&mut **tx)
            .await?;
    }

    Ok(CleanupReport {
        deleted_ids,
        retained_referenced,
    })
}
