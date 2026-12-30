use crate::{Error, Tx, require_read_committed, to_positive_i64, to_positive_u64};
use sqlx::Acquire;
use std::collections::BTreeMap;

/// Reviewed expired single-use cleanup candidate bound to its exact rule instance and revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CleanupCandidate {
    pub coupon_id: u64,
    pub instance_id: i64,
    pub revision: u64,
}

/// Server-clocked snapshot of unreferenced expired single-use cleanup candidates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpiredCleanupSnapshot {
    pub server_now_sec: i64,
    pub candidates: Vec<CleanupCandidate>,
}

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
) -> Result<ExpiredCleanupSnapshot, Error> {
    if limit <= 0 {
        return Err(Error::Invalid);
    }
    let store_i64 = to_positive_i64(store)?;
    let server_now_sec: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch from clock_timestamp()))::bigint")
            .fetch_one(&mut **tx)
            .await?;
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT r.coupon_id, r.instance_id, r.revision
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
    let mut candidates = rows
        .into_iter()
        .map(|(coupon_id, instance_id, revision)| {
            if instance_id <= 0 {
                return Err(Error::Invalid);
            }
            Ok(CleanupCandidate {
                coupon_id: to_positive_u64(coupon_id)?,
                instance_id,
                revision: to_positive_u64(revision)?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    candidates.sort_unstable();
    Ok(ExpiredCleanupSnapshot {
        server_now_sec,
        candidates,
    })
}

fn validate_cleanup_candidates(
    candidates: &[CleanupCandidate],
) -> Result<BTreeMap<i64, (i64, i64)>, Error> {
    let mut expected = BTreeMap::new();
    for candidate in candidates {
        let id_i64 = to_positive_i64(candidate.coupon_id)?;
        let rev_i64 = to_positive_i64(candidate.revision)?;
        if candidate.instance_id <= 0 {
            return Err(Error::Invalid);
        }
        if expected
            .insert(id_i64, (candidate.instance_id, rev_i64))
            .is_some()
        {
            return Err(Error::Invalid);
        }
    }
    Ok(expected)
}

async fn check_cutoff_not_future(tx: &mut Tx<'_>, cutoff_sec: i64) -> Result<(), Error> {
    if cutoff_sec <= 0 {
        return Err(Error::Invalid);
    }
    let db_now_sec: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch from clock_timestamp()))::bigint")
            .fetch_one(&mut **tx)
            .await?;
    if cutoff_sec > db_now_sec {
        return Err(Error::Invalid);
    }
    Ok(())
}

async fn lock_and_verify_with_cutoff(
    tx: &mut Tx<'_>,
    store_i64: i64,
    cutoff_sec: i64,
    expected: &BTreeMap<i64, (i64, i64)>,
) -> Result<Vec<CleanupCandidate>, Error> {
    if expected.is_empty() {
        return Ok(Vec::new());
    }
    let ids_i64: Vec<i64> = expected.keys().copied().collect();
    // Statement 1: acquire blocking FOR UPDATE locks in canonical coupon_id order (no SKIP LOCKED).
    let locked_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT r.coupon_id
         FROM baskrel_coupons.rules r
         WHERE r.store = $1
           AND r.coupon_id = ANY($2)
         ORDER BY r.coupon_id ASC
         FOR UPDATE OF r",
    )
    .bind(store_i64)
    .bind(&ids_i64)
    .fetch_all(&mut **tx)
    .await?;
    if locked_ids.len() != expected.len() {
        return Err(Error::Conflict);
    }
    // Statement 2: in a fresh READ COMMITTED snapshot taken strictly after all rule locks are held,
    // verify exact (coupon_id, instance_id, revision) equality and current eligibility.
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT r.coupon_id, r.instance_id, r.revision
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
         ORDER BY r.coupon_id ASC",
    )
    .bind(store_i64)
    .bind(cutoff_sec)
    .bind(&ids_i64)
    .fetch_all(&mut **tx)
    .await?;
    if rows.len() != expected.len() {
        return Err(Error::Conflict);
    }
    let mut verified = Vec::with_capacity(rows.len());
    for (coupon_id, instance_id, revision) in rows {
        if instance_id <= 0 || expected.get(&coupon_id).copied() != Some((instance_id, revision)) {
            return Err(Error::Conflict);
        }
        verified.push(CleanupCandidate {
            coupon_id: to_positive_u64(coupon_id)?,
            instance_id,
            revision: to_positive_u64(revision)?,
        });
    }
    Ok(verified)
}

/// Lock reviewed cleanup candidates (`FOR UPDATE`, never `SKIP LOCKED`) and verify
/// `cutoff_sec <= db_now_sec`, exact `(coupon_id, instance_id, revision)` equality,
/// and current expired, single-use, unreferenced eligibility.
///
/// Reviewed MCP confirmation on durable DB-backed hosts MUST consume approval
/// via `baskrel-access-postgres` alongside `lock_and_verify_cleanup_candidates(
/// tx, store, cutoff_sec, &candidates)` (reconstructing the exact command from
/// the locked verified set and preserved `cutoff_sec`) and
/// `cleanup_expired_candidates(tx, store, cutoff_sec, &verified)` inside one
/// single `READ COMMITTED` transaction so locks remain held: approval
/// consumption, successful execution evidence, and candidate deletion commit
/// atomically, while denial and rollback audit evidence survives failed
/// execution. In-memory `Access` is test-only and does not roll back on SQL
/// rollback.
pub async fn lock_and_verify_cleanup_candidates(
    tx: &mut Tx<'_>,
    store: u64,
    cutoff_sec: i64,
    expected: &[CleanupCandidate],
) -> Result<Vec<CleanupCandidate>, Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    let expected_map = validate_cleanup_candidates(expected)?;
    check_cutoff_not_future(tx, cutoff_sec).await?;
    lock_and_verify_with_cutoff(tx, store_i64, cutoff_sec, &expected_map).await
}

/// Delete an exact reviewed set of expired single-use unreferenced rule candidates.
///
/// Locks candidates with blocking `FOR UPDATE` (never `SKIP LOCKED`), unlike the
/// background sweeper [`cleanup_expired_single_use`]. For reviewed MCP
/// confirmation on durable DB-backed hosts, run inside the same single
/// `READ COMMITTED` transaction immediately after
/// [`lock_and_verify_cleanup_candidates`] and approval consumption via
/// `baskrel-access-postgres` so approval consumption, successful execution
/// evidence, and deletion commit atomically, while denial and rollback audit
/// evidence survives failed execution (in-memory `Access` is test-only and
/// does not roll back on SQL rollback).
pub async fn cleanup_expired_candidates(
    tx: &mut Tx<'_>,
    store: u64,
    cutoff_sec: i64,
    candidates: &[CleanupCandidate],
) -> Result<CleanupReport, Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    let expected_map = validate_cleanup_candidates(candidates)?;
    check_cutoff_not_future(tx, cutoff_sec).await?;

    let deleted_ids =
        if expected_map.is_empty() {
            Vec::new()
        } else {
            let mut sp = tx.begin().await?;
            let verified =
                match lock_and_verify_with_cutoff(&mut sp, store_i64, cutoff_sec, &expected_map)
                    .await
                {
                    Ok(v) => v,
                    Err(err) => {
                        sp.rollback().await?;
                        return Err(err);
                    }
                };
            let locked_ids: Vec<i64> = expected_map.keys().copied().collect();
            let deleted = match delete_unreferenced_locked(&mut sp, store_i64, &locked_ids).await {
                Ok(d) => d,
                Err(err) => {
                    sp.rollback().await?;
                    return Err(err);
                }
            };
            if deleted.len() != verified.len() {
                sp.rollback().await?;
                return Err(Error::Conflict);
            }
            sp.commit().await?;
            deleted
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

/// Report returned by [`cleanup_expired_single_use_pairs`] containing exact
/// deleted `(coupon_id, instance_id, revision)` rule identities.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairCleanupReport {
    pub deleted: Vec<CleanupCandidate>,
    pub retained_referenced: u64,
}

/// Delete expired, unreferenced, single-use rules strictly restricted to the exact
/// `(coupon_id, instance_id)` pairs in `allowed`.
///
/// Each pair in `allowed` must be positive and unique by `coupon_id` (distinct
/// `instance_id` values sharing a `coupon_id` are rejected; use
/// [`cleanup_expired_single_use_pairs`] when callers may pass multiple instances
/// sharing a `coupon_id`). Returns an empty report immediately when `allowed` is
/// empty.
///
/// Locks matching rules with `FOR UPDATE OF r SKIP LOCKED` in `(expires_at, coupon_id)`
/// order and re-checks `NOT EXISTS` in `usage_reservations` in a fresh post-lock snapshot.
pub async fn cleanup_expired_single_use_in_set(
    tx: &mut Tx<'_>,
    store: u64,
    now_sec: i64,
    allowed: &[(u64, i64)],
    limit: i64,
) -> Result<CleanupReport, Error> {
    let mut seen_ids = std::collections::BTreeSet::new();
    for &(coupon_id, instance_id) in allowed {
        let id_i64 = to_positive_i64(coupon_id)?;
        if instance_id <= 0 || !seen_ids.insert(id_i64) {
            return Err(Error::Invalid);
        }
    }
    let report = cleanup_expired_single_use_pairs(tx, store, now_sec, allowed, limit).await?;
    Ok(CleanupReport {
        deleted_ids: report.deleted.into_iter().map(|c| c.coupon_id).collect(),
        retained_referenced: report.retained_referenced,
    })
}

/// Delete expired, unreferenced, single-use rules strictly restricted to the exact
/// `(coupon_id, instance_id)` pairs in `allowed`, preserving instance identity.
///
/// Each pair in `allowed` must have positive IDs and be unique by
/// `(coupon_id, instance_id)` pair; distinct `instance_id` values sharing a
/// `coupon_id` are permitted. Returns an empty report immediately when `allowed`
/// is empty.
///
/// Locks matching rules with `FOR UPDATE OF r SKIP LOCKED` in
/// `(expires_at, coupon_id, instance_id)` order, re-checks `NOT EXISTS` in
/// `usage_reservations` in a fresh post-lock snapshot, and returns the exact
/// deleted `CleanupCandidate` rows from `DELETE ... RETURNING`.
pub async fn cleanup_expired_single_use_pairs(
    tx: &mut Tx<'_>,
    store: u64,
    now_sec: i64,
    allowed: &[(u64, i64)],
    limit: i64,
) -> Result<PairCleanupReport, Error> {
    require_read_committed(tx).await?;
    if limit <= 0 {
        return Err(Error::Invalid);
    }
    let store_i64 = to_positive_i64(store)?;
    if allowed.is_empty() {
        return Ok(PairCleanupReport {
            deleted: Vec::new(),
            retained_referenced: 0,
        });
    }

    let mut seen_pairs = std::collections::BTreeSet::new();
    let mut allowed_ids = Vec::with_capacity(allowed.len());
    let mut allowed_instances = Vec::with_capacity(allowed.len());
    for &(coupon_id, instance_id) in allowed {
        let id_i64 = to_positive_i64(coupon_id)?;
        if instance_id <= 0 || !seen_pairs.insert((id_i64, instance_id)) {
            return Err(Error::Invalid);
        }
        allowed_ids.push(id_i64);
        allowed_instances.push(instance_id);
    }

    let candidates: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT r.coupon_id, r.instance_id
         FROM baskrel_coupons.rules r
         JOIN unnest($3::bigint[], $4::bigint[]) AS allowed(coupon_id, instance_id)
           ON allowed.coupon_id = r.coupon_id
          AND allowed.instance_id = r.instance_id
         WHERE r.store = $1
           AND r.single_use
           AND r.expires_at IS NOT NULL
           AND r.expires_at <= $2
           AND NOT EXISTS (
               SELECT 1 FROM baskrel_coupons.usage_reservations u
               WHERE u.store = r.store AND u.coupon_id = r.coupon_id
           )
         ORDER BY r.expires_at ASC, r.coupon_id ASC, r.instance_id ASC
         LIMIT $5
         FOR UPDATE OF r SKIP LOCKED",
    )
    .bind(store_i64)
    .bind(now_sec)
    .bind(&allowed_ids)
    .bind(&allowed_instances)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?;

    let mut deleted = if candidates.is_empty() {
        Vec::new()
    } else {
        let del_ids: Vec<i64> = candidates.iter().map(|&(id, _)| id).collect();
        let del_instances: Vec<i64> = candidates.iter().map(|&(_, inst)| inst).collect();
        let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
            "DELETE FROM baskrel_coupons.rules r
             WHERE r.store = $1
               AND (r.coupon_id, r.instance_id) IN (
                   SELECT * FROM unnest($2::bigint[], $3::bigint[])
               )
               AND NOT EXISTS (
                   SELECT 1 FROM baskrel_coupons.usage_reservations u
                   WHERE u.store = $1 AND u.coupon_id = r.coupon_id
               )
             RETURNING r.coupon_id, r.instance_id, r.revision",
        )
        .bind(store_i64)
        .bind(&del_ids)
        .bind(&del_instances)
        .fetch_all(&mut **tx)
        .await?;
        rows.into_iter()
            .map(|(coupon_id, instance_id, revision)| {
                if instance_id <= 0 {
                    return Err(Error::Invalid);
                }
                Ok(CleanupCandidate {
                    coupon_id: to_positive_u64(coupon_id)?,
                    instance_id,
                    revision: to_positive_u64(revision)?,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?
    };
    deleted.sort_unstable();

    let retained_count: i64 = sqlx::query_scalar(
        "SELECT count(*)
         FROM baskrel_coupons.rules r
         JOIN unnest($3::bigint[], $4::bigint[]) AS allowed(coupon_id, instance_id)
           ON allowed.coupon_id = r.coupon_id
          AND allowed.instance_id = r.instance_id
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
    .bind(now_sec)
    .bind(&allowed_ids)
    .bind(&allowed_instances)
    .fetch_one(&mut **tx)
    .await?;
    let retained_referenced = u64::try_from(retained_count).map_err(|_| Error::Invalid)?;

    Ok(PairCleanupReport {
        deleted,
        retained_referenced,
    })
}
