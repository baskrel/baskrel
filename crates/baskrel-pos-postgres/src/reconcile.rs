//! Z-close archival into `baskrel-evidence-postgres` and day-end reconciliation
//! against host-supplied `DailyCompletionSummary` totals.

use crate::sessions::lock_session_row;
use crate::{Error, positive_i64, require_read_committed};
use baskrel_evidence_postgres as evidence;
use baskrel_pos::session::PostCloseVariance;
use baskrel_reports::close::{
    DailyCompletionSummary, Period, ReconciliationDataset, RegisterCloseSummary, Review,
    TenderBucketTotal, reconcile_day,
};
use serde::Serialize;
use sqlx::{Postgres, Transaction};
use std::collections::BTreeMap;

/// Request to freeze and archive one closed register session's Z-close summary.
pub struct ArchiveZCloseRequest<'a> {
    pub store: u64,
    pub register_id: u64,
    pub session_id: u64,
    pub report: &'a str,
    pub zone: &'a str,
    pub period_start_ms: Option<i64>,
    pub period_end_ms: Option<i64>,
    pub actor: u64,
    pub now_ms: i64,
    pub document: Vec<u8>,
}

/// Archived Z-close summary bound to its `Review::fingerprint()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedZClose {
    pub summary: RegisterCloseSummary,
    pub fingerprint: [u8; 32],
}

#[derive(Serialize)]
struct CloseSource<'a> {
    session_id: u64,
    register_id: u64,
    revision: u64,
    local_day: &'a str,
    tenders: &'a [TenderBucketTotal],
    post_close_variance_minor: i64,
}

fn checked_add_assign(total: &mut i64, value: i64) -> Result<(), Error> {
    *total = total.checked_add(value).ok_or(Error::Invalid)?;
    Ok(())
}

/// Build `RegisterCloseSummary` from the locked closed session and its exact-penny
/// captured `sale_tenders`, archive frozen facts/document under `Key::RegisterClose`,
/// and link it in `baskrel_pos.z_close_links`.
///
/// When both `expected_cash_minor` and `counted_cash_minor` are `None` (no float tracked),
/// `RegisterCloseSummary.expected_cash_minor` is recorded as `0` with `None` count and
/// variance. Passing `counted_cash_minor: Some(_)` without `expected_cash_minor` is
/// rejected with [`Error::Invalid`].
pub async fn archive_z_close<'t>(
    tx: &mut Transaction<'t, Postgres>,
    req: &ArchiveZCloseRequest<'_>,
) -> Result<ArchivedZClose, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(req.store)?;
    let register_id = positive_i64(req.register_id)?;
    let session_id = positive_i64(req.session_id)?;
    let actor = positive_i64(req.actor)?;
    if req.now_ms <= 0 || req.document.is_empty() {
        return Err(Error::Invalid);
    }

    let row = lock_session_row(tx, store_id, session_id).await?;
    if row.register_id != register_id {
        return Err(Error::Conflict);
    }
    if row.status != "closed" {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }

    let already_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM baskrel_pos.z_close_links
             WHERE store_id = $1 AND register_id = $2 AND report = $3 AND session_id = $4
         )",
    )
    .bind(store_id)
    .bind(register_id)
    .bind(req.report)
    .bind(session_id)
    .fetch_one(&mut **tx)
    .await?;
    if already_exists {
        return Err(Error::Conflict);
    }

    let local_day = row
        .closed_local_day
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .unwrap_or(&row.opened_local_day)
        .to_string();
    let start_ms = req.period_start_ms.unwrap_or(row.opened_at_ms);
    let end_ms = req
        .period_end_ms
        .unwrap_or(row.closed_at_ms.ok_or(Error::Invalid)?);
    if end_ms <= start_ms || req.now_ms < end_ms {
        return Err(Error::Invalid);
    }

    let tender_rows: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT direction, tender_code, applied_minor, rounding_delta_minor
         FROM baskrel_pos.sale_tenders
         WHERE store_id = $1 AND session_id = $2 AND status = 'captured'
         ORDER BY tender_code, payment_id",
    )
    .bind(store_id)
    .bind(session_id)
    .fetch_all(&mut **tx)
    .await?;

    let mut buckets: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    let mut gross_sales_minor = 0_i64;
    let mut refunds_minor = 0_i64;
    let mut cash_rounding_delta_minor = 0_i64;

    for (direction, tender_code, applied_minor, rounding_delta_minor) in tender_rows {
        let entry = buckets.entry(tender_code).or_insert((0, 0));
        match direction.as_str() {
            "capture" => {
                checked_add_assign(&mut entry.0, applied_minor)?;
                checked_add_assign(&mut gross_sales_minor, applied_minor)?;
                checked_add_assign(&mut cash_rounding_delta_minor, rounding_delta_minor)?;
            }
            "refund" => {
                checked_add_assign(&mut entry.1, applied_minor)?;
                checked_add_assign(&mut refunds_minor, applied_minor)?;
            }
            _ => return Err(Error::Invalid),
        }
    }

    let mut tenders = Vec::with_capacity(buckets.len());
    for (tender_code, (captures_minor, bucket_refunds_minor)) in buckets {
        let net_minor = captures_minor
            .checked_sub(bucket_refunds_minor)
            .ok_or(Error::Invalid)?;
        tenders.push(TenderBucketTotal {
            tender_code,
            captures_minor,
            refunds_minor: bucket_refunds_minor,
            net_minor,
        });
    }

    let post_close_variance_minor: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(delta_minor), 0)::bigint
         FROM baskrel_pos.post_close_variances
         WHERE store_id = $1 AND session_id = $2",
    )
    .bind(store_id)
    .bind(session_id)
    .fetch_one(&mut **tx)
    .await?;

    if row.counted_cash_minor.is_some() && row.expected_cash_minor.is_none() {
        return Err(Error::Invalid);
    }
    let mut summary = RegisterCloseSummary {
        store: req.store,
        register_id: req.register_id,
        session_id: req.session_id,
        currency: row.currency.clone(),
        local_day: local_day.clone(),
        start_ms,
        end_ms,
        gross_sales_minor,
        refunds_minor,
        cash_rounding_delta_minor,
        expected_cash_minor: row.expected_cash_minor.unwrap_or(0),
        counted_cash_minor: row.counted_cash_minor,
        cash_variance_minor: row.variance_minor,
        post_close_variance_minor,
        tenders,
        z_close_fingerprint: [0u8; 32],
    };

    let period = Period {
        store: req.store,
        report: req.report,
        day: &local_day,
        zone: req.zone,
        currency: &row.currency,
        start_ms,
        end_ms,
    };
    let source = CloseSource {
        session_id: req.session_id,
        register_id: req.register_id,
        revision: u64::try_from(row.revision).map_err(|_| Error::Invalid)?,
        local_day: &local_day,
        tenders: &summary.tenders,
        post_close_variance_minor,
    };
    let review = Review::prepare(period, &summary, &source, req.document.clone())?;
    let fingerprint = review.fingerprint();
    let frozen = review.finalize(fingerprint, req.now_ms)?;

    evidence::insert(
        tx,
        evidence::Key::RegisterClose {
            store: req.store,
            register: req.register_id,
            report: req.report,
            session: req.session_id,
        },
        &evidence::Record {
            actor: req.actor,
            at_ms: req.now_ms,
            facts: frozen.facts,
            document: frozen.document,
        },
    )
    .await?;

    summary.z_close_fingerprint = fingerprint;
    let summary_json = serde_json::to_string(&summary).map_err(|_| Error::Invalid)?;
    sqlx::query(
        "INSERT INTO baskrel_pos.z_close_links
         (store_id, register_id, session_id, report, local_day, currency,
          start_ms, end_ms, fingerprint, summary_json, archived_by, archived_at_ms)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::text::jsonb, $11, $12)",
    )
    .bind(store_id)
    .bind(register_id)
    .bind(session_id)
    .bind(req.report)
    .bind(&local_day)
    .bind(&row.currency)
    .bind(start_ms)
    .bind(end_ms)
    .bind(fingerprint.as_slice())
    .bind(summary_json)
    .bind(actor)
    .bind(req.now_ms)
    .execute(&mut **tx)
    .await?;

    Ok(ArchivedZClose {
        summary,
        fingerprint,
    })
}

/// Archive an immutable `PostCloseVariance` under `Key::RegisterVariance`
/// without altering any archived `Key::RegisterClose` record.
pub async fn append_variance_evidence<'t>(
    tx: &mut Transaction<'t, Postgres>,
    variance: &PostCloseVariance,
    document: Vec<u8>,
) -> Result<(), Error> {
    require_read_committed(tx).await?;
    variance.validate()?;
    if document.is_empty() {
        return Err(Error::Invalid);
    }
    let store_id = positive_i64(variance.store)?;
    let variance_id = positive_i64(variance.id)?;
    let register_id = positive_i64(variance.register_id)?;
    let session_id = positive_i64(variance.session_id)?;
    let recorded_by = positive_i64(variance.recorded_by)?;

    let row: Option<(i64, i64, i64, String, i64, i64)> = sqlx::query_as(
        "SELECT register_id, session_id, delta_minor, reason, recorded_by, at_ms
         FROM baskrel_pos.post_close_variances
         WHERE store_id = $1 AND variance_id = $2",
    )
    .bind(store_id)
    .bind(variance_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((ereg, esess, edelta, ereason, erec, eat)) = row else {
        return Err(Error::NotFound);
    };
    if (ereg, esess, edelta, ereason.as_str(), erec, eat)
        != (
            register_id,
            session_id,
            variance.delta_minor,
            variance.reason.as_str(),
            recorded_by,
            variance.at_ms,
        )
    {
        return Err(Error::Conflict);
    }

    let facts = serde_json::to_vec(variance).map_err(|_| Error::Invalid)?;
    evidence::insert(
        tx,
        evidence::Key::RegisterVariance {
            store: variance.store,
            register: variance.register_id,
            session: variance.session_id,
            variance: variance.id,
        },
        &evidence::Record {
            actor: variance.recorded_by,
            at_ms: variance.at_ms.max(1),
            facts,
            document,
        },
    )
    .await?;
    Ok(())
}

/// Load archived session summaries for `(store, report, day)`, incorporate the current
/// sum of immutable `post_close_variances`, and reconcile against `daily`.
pub async fn build_reconciliation<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store: u64,
    report: &str,
    day: &str,
    daily: &DailyCompletionSummary,
) -> Result<ReconciliationDataset, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    if report.trim().is_empty() || day.trim().is_empty() {
        return Err(Error::Invalid);
    }
    let rows: Vec<(i64, Vec<u8>, String)> = sqlx::query_as(
        "SELECT session_id, fingerprint, summary_json::text
         FROM baskrel_pos.z_close_links
         WHERE store_id = $1 AND report = $2 AND local_day = $3
         ORDER BY session_id",
    )
    .bind(store_id)
    .bind(report)
    .bind(day)
    .fetch_all(&mut **tx)
    .await?;

    let mut summaries = Vec::with_capacity(rows.len());
    for (session_id, fp_bytes, raw_json) in rows {
        let mut summary: RegisterCloseSummary =
            serde_json::from_str(&raw_json).map_err(|_| Error::Invalid)?;
        let expected_fp: [u8; 32] = fp_bytes.try_into().map_err(|_| Error::Invalid)?;
        if summary.z_close_fingerprint != expected_fp {
            return Err(Error::Conflict);
        }
        let variance_sum: i64 = sqlx::query_scalar(
            "SELECT COALESCE(sum(delta_minor), 0)::bigint
             FROM baskrel_pos.post_close_variances
             WHERE store_id = $1 AND session_id = $2",
        )
        .bind(store_id)
        .bind(session_id)
        .fetch_one(&mut **tx)
        .await?;
        summary.post_close_variance_minor = variance_sum;
        summaries.push(summary);
    }

    Ok(reconcile_day(&summaries, daily)?)
}
