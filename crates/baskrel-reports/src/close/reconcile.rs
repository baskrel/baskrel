//! Pure reconciliation contract comparing register Z-close summaries against a daily
//! completion report. Order-ledger tender totals are compared on an exact-penny basis
//! while cash rounding deltas, drawer variances, and post-close variances remain separate.
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{Cell, Column, Error, Fact, Kind, Result, Schema};

const MAX_DAY_LEN: usize = 16;
const MAX_CURRENCY_LEN: usize = 16;
const MAX_TENDER_CODE_LEN: usize = 32;
const RECONCILIATION_DATASET: &str = "register_close_reconciliation";

/// Exact-penny order-ledger tender bucket totals for one register session or daily report.
/// Cash rounding deltas are tracked separately on [`RegisterCloseSummary`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TenderBucketTotal {
    pub tender_code: String,
    pub captures_minor: i64,
    pub refunds_minor: i64,
    pub net_minor: i64,
}

/// Settled totals and drawer variance fields produced by a single register Z-close.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterCloseSummary {
    pub store: u64,
    pub register_id: u64,
    pub session_id: u64,
    pub currency: String,
    pub local_day: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub gross_sales_minor: i64,
    pub refunds_minor: i64,
    pub cash_rounding_delta_minor: i64,
    pub expected_cash_minor: i64,
    pub counted_cash_minor: Option<i64>,
    pub cash_variance_minor: Option<i64>,
    pub post_close_variance_minor: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_post_close_variance: bool,
    pub tenders: Vec<TenderBucketTotal>,
    pub z_close_fingerprint: [u8; 32],
}

/// Completed-order totals and exact-penny tender buckets for one store day.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailyCompletionSummary {
    pub store: u64,
    pub currency: String,
    pub day: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub gross_completed_minor: i64,
    pub refunds_minor: i64,
    pub tenders: Vec<TenderBucketTotal>,
}

/// Per-tender comparison row ordered deterministically by `tender_code`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TenderReconciliationRow {
    pub tender_code: String,
    pub z_close_net_minor: i64,
    pub daily_report_net_minor: i64,
    pub delta_minor: i64,
}

/// Overall reconciliation outcome for a store day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconciliationStatus {
    Balanced,
    Discrepancy,
}

/// Deterministic Z-close versus daily completion dataset suitable for `Review::prepare`
/// and tabular reporting via [`Schema`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconciliationDataset {
    pub store: u64,
    pub currency: String,
    pub day: String,
    pub session_count: usize,
    pub z_close_gross_minor: i64,
    pub daily_gross_minor: i64,
    pub gross_delta_minor: i64,
    pub z_close_refunds_minor: i64,
    pub daily_refunds_minor: i64,
    pub refunds_delta_minor: i64,
    pub cash_rounding_delta_minor: i64,
    pub drawer_variance_minor: i64,
    pub post_close_variance_minor: i64,
    pub tenders: Vec<TenderReconciliationRow>,
    pub status: ReconciliationStatus,
}

impl ReconciliationDataset {
    /// Additive report schema for per-tender reconciliation rows.
    pub fn report_schema() -> Result<Schema> {
        Schema::new(
            RECONCILIATION_DATASET,
            vec![
                Column::new("tender_code", "Tender Code", Kind::Text),
                Column::new("z_close_net_minor", "Z-Close Net", Kind::Cents),
                Column::new("daily_report_net_minor", "Daily Report Net", Kind::Cents),
                Column::new("delta_minor", "Delta", Kind::Cents),
            ],
        )
    }

    /// Emits one [`Fact`] per sorted tender row matching [`Self::report_schema`].
    pub fn to_report_facts(&self) -> Vec<Fact> {
        self.tenders
            .iter()
            .map(|row| Fact {
                id: format!("{}:{}:{}", self.store, self.day, row.tender_code),
                cells: vec![
                    Cell::Text(row.tender_code.clone()),
                    Cell::Number(row.z_close_net_minor),
                    Cell::Number(row.daily_report_net_minor),
                    Cell::Number(row.delta_minor),
                ],
            })
            .collect()
    }
}

/// Reconciles register Z-close summaries against the store's daily completion summary.
///
/// Deltas are computed as `z_close - daily`. Offsetting drawer or post-close variances
/// across separate register sessions still yield [`ReconciliationStatus::Discrepancy`].
pub fn reconcile_day(
    z_closes: &[RegisterCloseSummary],
    daily: &DailyCompletionSummary,
) -> Result<ReconciliationDataset> {
    if daily.store == 0 || daily.end_ms <= daily.start_ms {
        return Err(Error::Invalid);
    }
    validate_token(&daily.currency, MAX_CURRENCY_LEN)?;
    validate_token(&daily.day, MAX_DAY_LEN)?;

    let mut buckets = collect_daily_tenders(&daily.tenders)?;
    let mut seen_sessions = BTreeSet::new();
    let mut z_close_gross_minor = 0i64;
    let mut z_close_refunds_minor = 0i64;
    let mut cash_rounding_delta_minor = 0i64;
    let mut drawer_variance_minor = 0i64;
    let mut post_close_variance_minor = 0i64;
    let mut has_register_variance = false;

    for close in z_closes {
        if close.store != daily.store
            || close.register_id == 0
            || close.session_id == 0
            || close.currency != daily.currency
            || close.local_day != daily.day
            || close.end_ms <= close.start_ms
        {
            return Err(Error::Invalid);
        }
        if !seen_sessions.insert(close.session_id) {
            return Err(Error::Duplicate);
        }
        let session_drawer_variance = validate_drawer_variance(close)?;
        if session_drawer_variance != 0
            || close.post_close_variance_minor != 0
            || close.has_post_close_variance
        {
            has_register_variance = true;
        }
        accumulate_close_tenders(&close.tenders, &mut buckets)?;

        checked_add_assign(&mut z_close_gross_minor, close.gross_sales_minor)?;
        checked_add_assign(&mut z_close_refunds_minor, close.refunds_minor)?;
        checked_add_assign(
            &mut cash_rounding_delta_minor,
            close.cash_rounding_delta_minor,
        )?;
        checked_add_assign(&mut drawer_variance_minor, session_drawer_variance)?;
        checked_add_assign(
            &mut post_close_variance_minor,
            close.post_close_variance_minor,
        )?;
    }

    let gross_delta_minor = z_close_gross_minor
        .checked_sub(daily.gross_completed_minor)
        .ok_or(Error::Overflow)?;
    let refunds_delta_minor = z_close_refunds_minor
        .checked_sub(daily.refunds_minor)
        .ok_or(Error::Overflow)?;

    let mut tenders = Vec::with_capacity(buckets.len());
    let mut has_tender_delta = false;
    for (tender_code, (z_close_net_minor, daily_report_net_minor)) in buckets {
        let delta_minor = z_close_net_minor
            .checked_sub(daily_report_net_minor)
            .ok_or(Error::Overflow)?;
        if delta_minor != 0 {
            has_tender_delta = true;
        }
        tenders.push(TenderReconciliationRow {
            tender_code,
            z_close_net_minor,
            daily_report_net_minor,
            delta_minor,
        });
    }

    let status = if gross_delta_minor == 0
        && refunds_delta_minor == 0
        && drawer_variance_minor == 0
        && post_close_variance_minor == 0
        && !has_register_variance
        && !has_tender_delta
    {
        ReconciliationStatus::Balanced
    } else {
        ReconciliationStatus::Discrepancy
    };

    Ok(ReconciliationDataset {
        store: daily.store,
        currency: daily.currency.clone(),
        day: daily.day.clone(),
        session_count: z_closes.len(),
        z_close_gross_minor,
        daily_gross_minor: daily.gross_completed_minor,
        gross_delta_minor,
        z_close_refunds_minor,
        daily_refunds_minor: daily.refunds_minor,
        refunds_delta_minor,
        cash_rounding_delta_minor,
        drawer_variance_minor,
        post_close_variance_minor,
        tenders,
        status,
    })
}

fn validate_token(value: &str, max_len: usize) -> Result<()> {
    if value.is_empty()
        || value.len() > max_len
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn validate_tender_code(code: &str) -> Result<()> {
    if !(1..=MAX_TENDER_CODE_LEN).contains(&code.len())
        || !code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn validate_tender(tender: &TenderBucketTotal) -> Result<()> {
    validate_tender_code(&tender.tender_code)?;
    let expected_net = tender
        .captures_minor
        .checked_sub(tender.refunds_minor)
        .ok_or(Error::Overflow)?;
    if expected_net != tender.net_minor {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn validate_drawer_variance(close: &RegisterCloseSummary) -> Result<i64> {
    match (close.counted_cash_minor, close.cash_variance_minor) {
        (None, None) => Ok(0),
        (Some(counted), Some(variance)) => {
            let expected = counted
                .checked_sub(close.expected_cash_minor)
                .ok_or(Error::Overflow)?;
            if expected != variance {
                return Err(Error::Invalid);
            }
            Ok(variance)
        }
        (None, Some(_)) | (Some(_), None) => Err(Error::Invalid),
    }
}

fn collect_daily_tenders(tenders: &[TenderBucketTotal]) -> Result<BTreeMap<String, (i64, i64)>> {
    let mut map = BTreeMap::new();
    for tender in tenders {
        validate_tender(tender)?;
        if map
            .insert(tender.tender_code.clone(), (0, tender.net_minor))
            .is_some()
        {
            return Err(Error::Duplicate);
        }
    }
    Ok(map)
}

fn accumulate_close_tenders(
    tenders: &[TenderBucketTotal],
    buckets: &mut BTreeMap<String, (i64, i64)>,
) -> Result<()> {
    let mut seen = BTreeSet::new();
    for tender in tenders {
        validate_tender(tender)?;
        if !seen.insert(tender.tender_code.as_str()) {
            return Err(Error::Duplicate);
        }
        let entry = buckets.entry(tender.tender_code.clone()).or_insert((0, 0));
        checked_add_assign(&mut entry.0, tender.net_minor)?;
    }
    Ok(())
}

fn checked_add_assign(total: &mut i64, value: i64) -> Result<()> {
    *total = total.checked_add(value).ok_or(Error::Overflow)?;
    Ok(())
}
