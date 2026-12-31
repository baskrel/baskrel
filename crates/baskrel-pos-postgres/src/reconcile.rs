//! Z-close preparation, fingerprint-verified archival into `baskrel-evidence-postgres`,
//! and day-end reconciliation against host-supplied `DailyCompletionSummary` totals.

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
use std::collections::{BTreeMap, BTreeSet};

/// Request to prepare one closed register session's Z-close review for approval.
pub struct PrepareZCloseRequest<'a> {
    pub store: u64,
    pub register_id: u64,
    pub session_id: u64,
    pub report: &'a str,
    pub zone: &'a str,
    pub period_start_ms: Option<i64>,
    pub period_end_ms: Option<i64>,
    pub document: Vec<u8>,
}

/// Prepared Z-close summary awaiting independent review of `fingerprint`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedZClose {
    pub summary: RegisterCloseSummary,
    pub fingerprint: [u8; 32],
    pub source_digest: [u8; 32],
}

/// Request to finalize and archive a previously reviewed closed register session's Z-close.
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
    pub expected_fingerprint: [u8; 32],
}

/// Archived Z-close summary bound to its independently approved `Review::fingerprint()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedZClose {
    pub summary: RegisterCloseSummary,
    pub fingerprint: [u8; 32],
}

#[derive(Clone, Debug, Serialize)]
struct ReclassSource {
    reclassification_id: i64,
    order_id: i64,
    payment_id: String,
    from_tender_code: String,
    to_tender_code: String,
    amount_minor: i64,
    reason: String,
    at_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
struct VarianceSource {
    variance_id: i64,
    order_id: Option<i64>,
    tender_code: Option<String>,
    delta_minor: i64,
    reason: String,
    at_ms: i64,
}

#[derive(Serialize)]
struct VarianceEvidenceFacts<'a> {
    id: u64,
    store: u64,
    register_id: u64,
    session_id: u64,
    order_id: Option<i64>,
    tender_code: Option<&'a str>,
    delta_minor: i64,
    reason: &'a str,
    recorded_by: u64,
    at_ms: i64,
}

#[derive(Serialize)]
struct CloseSource<'a> {
    session_id: u64,
    register_id: u64,
    revision: u64,
    local_day: &'a str,
    gross_sales_minor: i64,
    tenders: &'a [TenderBucketTotal],
    reclassifications: &'a [ReclassSource],
    post_close_reclassifications: &'a [ReclassSource],
    post_close_variances: &'a [VarianceSource],
    post_close_variance_minor: i64,
    has_post_close_variance: bool,
}

struct ComputedClose {
    summary: RegisterCloseSummary,
    review: Review,
    local_day: String,
    currency: String,
    start_ms: i64,
    end_ms: i64,
}

fn checked_add_assign(total: &mut i64, value: i64) -> Result<(), Error> {
    *total = total.checked_add(value).ok_or(Error::Invalid)?;
    Ok(())
}

fn checked_sub_assign(total: &mut i64, value: i64) -> Result<(), Error> {
    *total = total.checked_sub(value).ok_or(Error::Invalid)?;
    Ok(())
}

async fn load_post_close_reclassifications<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    session_id: i64,
) -> Result<Vec<ReclassSource>, Error> {
    type ReclassRow = (i64, i64, String, String, String, i64, String, i64);
    let rows: Vec<ReclassRow> = sqlx::query_as(
        "SELECT r.reclassification_id, r.order_id, r.payment_id::text,
                r.from_tender_code, r.to_tender_code, r.amount_minor, r.reason, r.at_ms
         FROM baskrel_pos.tender_reclassifications r
         JOIN baskrel_pos.sale_tenders t
           ON t.store_id = r.store_id AND t.order_id = r.order_id AND t.payment_id = r.payment_id
         WHERE r.store_id = $1 AND t.session_id = $2 AND r.post_close
         ORDER BY r.reclassification_id",
    )
    .bind(store_id)
    .bind(session_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(
                reclassification_id,
                order_id,
                payment_id,
                from_tender_code,
                to_tender_code,
                amount_minor,
                reason,
                at_ms,
            )| ReclassSource {
                reclassification_id,
                order_id,
                payment_id,
                from_tender_code,
                to_tender_code,
                amount_minor,
                reason,
                at_ms,
            },
        )
        .collect())
}

async fn load_post_close_variance_summary<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    session_id: i64,
) -> Result<(Vec<VarianceSource>, i64, Vec<ReclassSource>, bool), Error> {
    type Row = (i64, Option<i64>, Option<String>, i64, String, i64);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT variance_id, order_id, tender_code, delta_minor, reason, at_ms
         FROM baskrel_pos.post_close_variances
         WHERE store_id = $1 AND session_id = $2
         ORDER BY variance_id",
    )
    .bind(store_id)
    .bind(session_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut total = 0_i64;
    let mut variances = Vec::with_capacity(rows.len());
    for (variance_id, order_id, tender_code, delta_minor, reason, at_ms) in rows {
        checked_add_assign(&mut total, delta_minor)?;
        variances.push(VarianceSource {
            variance_id,
            order_id,
            tender_code,
            delta_minor,
            reason,
            at_ms,
        });
    }
    let post_close_reclassifications =
        load_post_close_reclassifications(tx, store_id, session_id).await?;
    let has_any = !variances.is_empty() || !post_close_reclassifications.is_empty();
    Ok((variances, total, post_close_reclassifications, has_any))
}

#[allow(clippy::too_many_arguments)]
async fn compute_close_review<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store: u64,
    register_id_u64: u64,
    session_id_u64: u64,
    report: &str,
    zone: &str,
    period_start_ms: Option<i64>,
    period_end_ms: Option<i64>,
    document: Vec<u8>,
) -> Result<ComputedClose, Error> {
    let store_id = positive_i64(store)?;
    let register_id = positive_i64(register_id_u64)?;
    let session_id = positive_i64(session_id_u64)?;
    if document.is_empty() {
        return Err(Error::Invalid);
    }

    let row = lock_session_row(tx, store_id, session_id).await?;
    if row.register_id != register_id {
        return Err(Error::Conflict);
    }
    if row.status != "closed" {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }
    if row.counted_cash_minor.is_some() && row.expected_cash_minor.is_none() {
        return Err(Error::Invalid);
    }

    let local_day = row
        .closed_local_day
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .unwrap_or(&row.opened_local_day)
        .to_string();
    let start_ms = period_start_ms.unwrap_or(row.opened_at_ms);
    let end_ms = period_end_ms.unwrap_or(row.closed_at_ms.ok_or(Error::Invalid)?);
    if end_ms <= start_ms {
        return Err(Error::Invalid);
    }

    // Completed-order gross revenue attributed strictly to the completion session;
    // open_partial and aborted sales are excluded.
    let completed_gross_rows: Vec<i64> = sqlx::query_scalar(
        "SELECT order_gross_minor
         FROM baskrel_pos.sales
         WHERE store_id = $1 AND state = 'completed' AND completed_session_id = $2
         ORDER BY order_id",
    )
    .bind(store_id)
    .bind(session_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut gross_sales_minor = 0_i64;
    for gross in completed_gross_rows {
        checked_add_assign(&mut gross_sales_minor, gross)?;
    }

    // Settlement cutoff at session close: exclude post-close refunds.
    let tender_rows: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT direction, tender_code, applied_minor, rounding_delta_minor
         FROM baskrel_pos.sale_tenders
         WHERE store_id = $1 AND session_id = $2 AND status = 'captured' AND NOT post_close
         ORDER BY tender_code, payment_id",
    )
    .bind(store_id)
    .bind(session_id)
    .fetch_all(&mut **tx)
    .await?;

    let mut buckets: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    let mut refunds_minor = 0_i64;
    let mut cash_rounding_delta_minor = 0_i64;

    for (direction, tender_code, applied_minor, rounding_delta_minor) in tender_rows {
        let entry = buckets.entry(tender_code).or_insert((0, 0));
        match direction.as_str() {
            "capture" => {
                checked_add_assign(&mut entry.0, applied_minor)?;
                checked_add_assign(&mut cash_rounding_delta_minor, rounding_delta_minor)?;
            }
            "refund" => {
                checked_add_assign(&mut entry.1, applied_minor)?;
                checked_add_assign(&mut refunds_minor, applied_minor)?;
                checked_sub_assign(&mut cash_rounding_delta_minor, rounding_delta_minor)?;
            }
            _ => return Err(Error::Invalid),
        }
    }

    // Apply pre-close append-only tender reclassifications for completed sales in this session
    // without mutating sale_tenders or baskrel_payments.events. Post-close corrections are
    // excluded from the frozen tender buckets and instead flag has_post_close_variance.
    type ReclassRow = (i64, i64, String, String, String, i64, String, i64);
    let reclass_rows: Vec<ReclassRow> = sqlx::query_as(
        "SELECT r.reclassification_id, r.order_id, r.payment_id::text,
                r.from_tender_code, r.to_tender_code, r.amount_minor, r.reason, r.at_ms
         FROM baskrel_pos.tender_reclassifications r
         JOIN baskrel_pos.sale_tenders t
           ON t.store_id = r.store_id AND t.order_id = r.order_id AND t.payment_id = r.payment_id
         JOIN baskrel_pos.sales s
           ON s.store_id = r.store_id AND s.order_id = r.order_id
         WHERE r.store_id = $1
           AND s.state = 'completed'
           AND t.session_id = $2
           AND t.direction = 'capture'
           AND t.status = 'captured'
           AND NOT t.post_close
           AND NOT r.post_close
         ORDER BY r.reclassification_id",
    )
    .bind(store_id)
    .bind(session_id)
    .fetch_all(&mut **tx)
    .await?;

    let mut reclassifications = Vec::with_capacity(reclass_rows.len());
    for (
        reclassification_id,
        order_id,
        payment_id,
        from_code,
        to_code,
        amount_minor,
        reason,
        at_ms,
    ) in reclass_rows
    {
        let from_entry = buckets.get_mut(&from_code).ok_or(Error::Conflict)?;
        if from_entry.0 < amount_minor {
            return Err(Error::Conflict);
        }
        from_entry.0 -= amount_minor;
        let to_entry = buckets.entry(to_code.clone()).or_insert((0, 0));
        checked_add_assign(&mut to_entry.0, amount_minor)?;
        reclassifications.push(ReclassSource {
            reclassification_id,
            order_id,
            payment_id,
            from_tender_code: from_code,
            to_tender_code: to_code,
            amount_minor,
            reason,
            at_ms,
        });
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

    let (
        post_close_variances,
        post_close_variance_minor,
        post_close_reclassifications,
        has_post_close_variance,
    ) = load_post_close_variance_summary(tx, store_id, session_id).await?;

    let summary = RegisterCloseSummary {
        store,
        register_id: register_id_u64,
        session_id: session_id_u64,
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
        has_post_close_variance,
        tenders,
        z_close_fingerprint: [0u8; 32],
    };

    let period = Period {
        store,
        report,
        day: &local_day,
        zone,
        currency: &row.currency,
        start_ms,
        end_ms,
    };
    let source = CloseSource {
        session_id: session_id_u64,
        register_id: register_id_u64,
        revision: u64::try_from(row.revision).map_err(|_| Error::Invalid)?,
        local_day: &local_day,
        gross_sales_minor,
        tenders: &summary.tenders,
        reclassifications: &reclassifications,
        post_close_reclassifications: &post_close_reclassifications,
        post_close_variances: &post_close_variances,
        post_close_variance_minor,
        has_post_close_variance,
    };
    let review = Review::prepare(period, &summary, &source, document)?;
    Ok(ComputedClose {
        summary,
        review,
        local_day,
        currency: row.currency,
        start_ms,
        end_ms,
    })
}

/// Prepare a closed register session's Z-close summary and review fingerprint
/// without archiving any evidence. Callers present `fingerprint` for independent
/// review before passing it to [`archive_z_close`].
pub async fn prepare_z_close<'t>(
    tx: &mut Transaction<'t, Postgres>,
    req: &PrepareZCloseRequest<'_>,
) -> Result<PreparedZClose, Error> {
    require_read_committed(tx).await?;
    let mut computed = compute_close_review(
        tx,
        req.store,
        req.register_id,
        req.session_id,
        req.report,
        req.zone,
        req.period_start_ms,
        req.period_end_ms,
        req.document.clone(),
    )
    .await?;
    let fingerprint = computed.review.fingerprint();
    let source_digest = computed.review.source_digest();
    computed.summary.z_close_fingerprint = fingerprint;
    Ok(PreparedZClose {
        summary: computed.summary,
        fingerprint,
        source_digest,
    })
}

/// Recompute the locked closed session's Z-close summary, verify it against the
/// independently reviewed `req.expected_fingerprint` via `Review::finalize`, archive
/// frozen facts/document under `Key::RegisterClose`, and link it in
/// `baskrel_pos.z_close_links`.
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

    let mut computed = compute_close_review(
        tx,
        req.store,
        req.register_id,
        req.session_id,
        req.report,
        req.zone,
        req.period_start_ms,
        req.period_end_ms,
        req.document.clone(),
    )
    .await?;
    if req.now_ms < computed.end_ms {
        return Err(Error::Invalid);
    }

    let frozen = computed
        .review
        .finalize(req.expected_fingerprint, req.now_ms)?;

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

    computed.summary.z_close_fingerprint = req.expected_fingerprint;
    let summary_json = serde_json::to_string(&computed.summary).map_err(|_| Error::Invalid)?;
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
    .bind(&computed.local_day)
    .bind(&computed.currency)
    .bind(computed.start_ms)
    .bind(computed.end_ms)
    .bind(req.expected_fingerprint.as_slice())
    .bind(summary_json)
    .bind(actor)
    .bind(req.now_ms)
    .execute(&mut **tx)
    .await?;

    Ok(ArchivedZClose {
        summary: computed.summary,
        fingerprint: req.expected_fingerprint,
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
    if document.is_empty() {
        return Err(Error::Invalid);
    }
    let store_id = positive_i64(variance.store)?;
    let variance_id = positive_i64(variance.id)?;
    let register_id = positive_i64(variance.register_id)?;
    let session_id = positive_i64(variance.session_id)?;
    let recorded_by = positive_i64(variance.recorded_by)?;

    type VarRow = (i64, i64, Option<i64>, Option<String>, i64, String, i64, i64);
    let row: Option<VarRow> = sqlx::query_as(
        "SELECT register_id, session_id, order_id, tender_code, delta_minor, reason, recorded_by, at_ms
         FROM baskrel_pos.post_close_variances
         WHERE store_id = $1 AND variance_id = $2",
    )
    .bind(store_id)
    .bind(variance_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((ereg, esess, eorder_id, etender_code, edelta, ereason, erec, eat)) = row else {
        return Err(Error::NotFound);
    };
    variance.validate()?;
    let expected_order_id = variance.order_id.map(positive_i64).transpose()?;
    if (
        ereg,
        esess,
        eorder_id,
        etender_code.as_deref(),
        edelta,
        ereason.as_str(),
        erec,
        eat,
    ) != (
        register_id,
        session_id,
        expected_order_id,
        variance.tender_code.as_deref(),
        variance.delta_minor,
        variance.reason.as_str(),
        recorded_by,
        variance.at_ms,
    ) {
        return Err(Error::Conflict);
    }

    let facts = serde_json::to_vec(&VarianceEvidenceFacts {
        id: variance.id,
        store: variance.store,
        register_id: variance.register_id,
        session_id: variance.session_id,
        order_id: eorder_id,
        tender_code: etender_code.as_deref(),
        delta_minor: variance.delta_minor,
        reason: &variance.reason,
        recorded_by: variance.recorded_by,
        at_ms: variance.at_ms,
    })
    .map_err(|_| Error::Invalid)?;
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

/// Load checksum-verified `Key::RegisterClose` evidence for `(store, report, day)`,
/// verify link-row `summary_json` against the authenticated `record.facts`, apply
/// current `post_close_variances` (including intra-session offsetting adjustments),
/// and reconcile against `daily`.
pub async fn build_reconciliation<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store: u64,
    report: &str,
    day: &str,
    daily: &DailyCompletionSummary,
) -> Result<ReconciliationDataset, Error> {
    let store_id = validate_day(tx, store, report, day, daily).await?;
    let rows: Vec<ZCloseLinkRow> = sqlx::query_as(
        "SELECT register_id, session_id, currency, local_day, start_ms, end_ms,
                fingerprint, summary_json::text AS summary_json
         FROM baskrel_pos.z_close_links
         WHERE store_id = $1 AND report = $2 AND local_day = $3
         ORDER BY session_id",
    )
    .bind(store_id)
    .bind(report)
    .bind(day)
    .fetch_all(&mut **tx)
    .await?;

    reconcile_links(tx, store_id, report, daily, rows).await
}

/// The resulting day and its exact register, session and evidence fingerprint bindings.
pub struct ScopedReconciliation {
    pub dataset: ReconciliationDataset,
    pub links: Vec<(i64, i64, Vec<u8>)>,
}

/// Check every register/session pair in one locked link snapshot before reading
/// evidence. Only the authorized rows from that statement enter reconciliation.
pub async fn build_reconciliation_scoped(
    tx: &mut Transaction<'_, Postgres>,
    store: u64,
    report: &str,
    day: &str,
    daily: &DailyCompletionSummary,
    allowed: &BTreeSet<(i64, i64)>,
) -> Result<ScopedReconciliation, Error> {
    let store_id = validate_day(tx, store, report, day, daily).await?;
    let (registers, sessions): (Vec<_>, Vec<_>) = allowed.iter().copied().unzip();
    let rows: Vec<ZCloseLinkRow> = sqlx::query_as(
        "SELECT register_id, session_id, currency, local_day, start_ms, end_ms, fingerprint,
                CASE WHEN (register_id, session_id) IN
                    (SELECT * FROM unnest($4::bigint[], $5::bigint[]))
                THEN summary_json::text END AS summary_json
         FROM baskrel_pos.z_close_links
         WHERE store_id = $1 AND report = $2 AND local_day = $3
         ORDER BY session_id FOR SHARE",
    )
    .bind(store_id)
    .bind(report)
    .bind(day)
    .bind(registers)
    .bind(sessions)
    .fetch_all(&mut **tx)
    .await?;
    if rows.iter().any(|row| row.summary_json.is_none()) {
        return Err(Error::NotFound);
    }
    // Variance writers lock their session FOR UPDATE. Acquire all sessions
    // before reading the first adjustment in a fresh statement.
    let session_ids: Vec<_> = rows.iter().map(|row| row.session_id).collect();
    let locked = sqlx::query(
        "SELECT session_id FROM baskrel_pos.sessions
         WHERE store_id = $1 AND session_id = ANY($2)
         ORDER BY session_id FOR SHARE",
    )
    .bind(store_id)
    .bind(session_ids)
    .execute(&mut **tx)
    .await?;
    if locked.rows_affected() != rows.len() as u64 {
        return Err(Error::Conflict);
    }
    let links = rows
        .iter()
        .map(|row| (row.register_id, row.session_id, row.fingerprint.clone()))
        .collect();
    let dataset = reconcile_links(tx, store_id, report, daily, rows).await?;
    Ok(ScopedReconciliation { dataset, links })
}

async fn validate_day(
    tx: &mut Transaction<'_, Postgres>,
    store: u64,
    report: &str,
    day: &str,
    daily: &DailyCompletionSummary,
) -> Result<i64, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    if report.trim().is_empty() || day.trim().is_empty() {
        return Err(Error::Invalid);
    }
    if store != daily.store || day != daily.day {
        return Err(Error::Invalid);
    }
    // Validate daily summary upfront even when zero Z-close links exist.
    reconcile_day(&[], daily)?;

    Ok(store_id)
}

#[derive(sqlx::FromRow)]
struct ZCloseLinkRow {
    register_id: i64,
    session_id: i64,
    currency: String,
    local_day: String,
    start_ms: i64,
    end_ms: i64,
    fingerprint: Vec<u8>,
    summary_json: Option<String>,
}

async fn reconcile_links(
    tx: &mut Transaction<'_, Postgres>,
    store_id: i64,
    report: &str,
    daily: &DailyCompletionSummary,
    rows: Vec<ZCloseLinkRow>,
) -> Result<ReconciliationDataset, Error> {
    let store = daily.store;
    let mut summaries = Vec::with_capacity(rows.len());
    for row in rows {
        let register_u64 = u64::try_from(row.register_id).map_err(|_| Error::Invalid)?;
        let session_u64 = u64::try_from(row.session_id).map_err(|_| Error::Invalid)?;
        let expected_fp: [u8; 32] = row.fingerprint.try_into().map_err(|_| Error::Invalid)?;

        let record = evidence::load(
            tx,
            evidence::Key::RegisterClose {
                store,
                register: register_u64,
                report,
                session: session_u64,
            },
        )
        .await?
        .ok_or(Error::Conflict)?;

        if Review::evidence_fingerprint(&record.facts, &record.document) != expected_fp {
            return Err(Error::Conflict);
        }
        let envelope: serde_json::Value =
            serde_json::from_slice(&record.facts).map_err(|_| Error::Conflict)?;
        let verified_statement = envelope.get("statement").cloned().ok_or(Error::Conflict)?;
        let mut verified_summary: RegisterCloseSummary =
            serde_json::from_value(verified_statement).map_err(|_| Error::Conflict)?;
        if verified_summary.store != store
            || verified_summary.register_id != register_u64
            || verified_summary.session_id != session_u64
            || verified_summary.currency != row.currency
            || verified_summary.local_day != row.local_day
            || verified_summary.start_ms != row.start_ms
            || verified_summary.end_ms != row.end_ms
        {
            return Err(Error::Conflict);
        }
        verified_summary.z_close_fingerprint = expected_fp;

        let link_summary: RegisterCloseSummary =
            serde_json::from_str(&row.summary_json.ok_or(Error::Conflict)?)
                .map_err(|_| Error::Conflict)?;
        if link_summary != verified_summary {
            return Err(Error::Conflict);
        }

        let (_variances, variance_sum, _post_close_reclasses, has_variance) =
            load_post_close_variance_summary(tx, store_id, row.session_id).await?;
        verified_summary.post_close_variance_minor = variance_sum;
        verified_summary.has_post_close_variance = has_variance;
        summaries.push(verified_summary);
    }

    Ok(reconcile_day(&summaries, daily)?)
}
