//! Tender catalog, cash rounding, split-tender settlement planning,
//! reclassification validation, and deterministic refund allocation.

use crate::Error;
use baskrel_values::ArithmeticError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fmt;

const ZERO_DIGEST: [u8; 32] = [0u8; 32];

/// Semantic tender category governing change, rounding, and reclassification rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TenderKind {
    Cash,
    ExternalTerminal,
    GiftCard,
    Promo,
    ManualOther,
}

fn is_reclassifiable_kind(kind: TenderKind) -> bool {
    matches!(
        kind,
        TenderKind::Cash | TenderKind::ExternalTerminal | TenderKind::ManualOther
    )
}

/// Store-configured specification for one tender code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenderSpec {
    pub code: String,
    pub kind: TenderKind,
    pub label: String,
    pub accepts_change: bool,
    pub cash_rounding_eligible: bool,
    pub reclassifiable: bool,
    pub refund_priority: u16,
    pub enabled: bool,
}

/// Validate tender code format (`^[a-z0-9_-]{1,32}$`) shared across domain,
/// persistence, and Z-close reporting layers.
pub fn validate_tender_code(code: &str) -> Result<(), Error> {
    if !(1..=32).contains(&code.len())
        || !code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(Error::InvalidTender);
    }
    Ok(())
}

fn is_pan_separator(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '-' | '_' | '.' | '\u{2010}'
                ..='\u{2015}' | '\u{2212}' | '\u{FE58}' | '\u{FE63}' | '\u{FF0D}'
        )
}

/// Validate an optional external provider reference for a tender kind.
///
/// Prohibited on `Cash`, `GiftCard`, and `Promo` tenders. Requires
/// `^[A-Za-z0-9:._-]{1,64}$`, rejects PAN-like runs of 13+ ASCII digits
/// (consecutive or separated by whitespace, `-`, Unicode dashes, `_`, or `.`),
/// and rejects unseparated alphanumeric tokens of 24+ characters while allowing
/// delimited provider references such as `"order-2026:1234567-0_1"`.
pub fn validate_external_ref(kind: TenderKind, reference: Option<&str>) -> Result<(), Error> {
    let Some(raw) = reference else {
        return Ok(());
    };
    if matches!(
        kind,
        TenderKind::Cash | TenderKind::GiftCard | TenderKind::Promo
    ) {
        return Err(Error::InvalidTender);
    }
    if !(1..=64).contains(&raw.len())
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'.' | b'_' | b'-'))
    {
        return Err(Error::InvalidTender);
    }
    if raw
        .split([':', '.', '_', '-'])
        .any(|segment| segment.len() >= 24)
    {
        return Err(Error::InvalidTender);
    }
    let mut digit_run = 0usize;
    for ch in raw.chars() {
        if ch.is_ascii_digit() {
            digit_run += 1;
            if digit_run >= 13 {
                return Err(Error::InvalidTender);
            }
        } else if !is_pan_separator(ch) {
            digit_run = 0;
        }
    }
    Ok(())
}

/// Validated catalog of unique tender specifications.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenderCatalog {
    specs: BTreeMap<String, TenderSpec>,
}

impl TenderCatalog {
    /// Validate uniqueness and capability constraints across all tender specs.
    pub fn new(specs: Vec<TenderSpec>) -> Result<Self, Error> {
        let mut map = BTreeMap::new();
        for spec in specs {
            validate_tender_code(&spec.code)?;
            if spec.label.trim().is_empty() {
                return Err(Error::InvalidTender);
            }
            if (spec.cash_rounding_eligible || spec.accepts_change) && spec.kind != TenderKind::Cash
            {
                return Err(Error::InvalidTender);
            }
            if spec.reclassifiable && !is_reclassifiable_kind(spec.kind) {
                return Err(Error::InvalidTender);
            }
            if map.insert(spec.code.clone(), spec).is_some() {
                return Err(Error::InvalidTender);
            }
        }
        Ok(Self { specs: map })
    }

    pub fn get(&self, code: &str) -> Option<&TenderSpec> {
        self.specs.get(code)
    }

    pub fn specs(&self) -> impl Iterator<Item = &TenderSpec> {
        self.specs.values()
    }
}

/// Rounding rule applied at most once to the cash settling portion only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CashRoundingPolicy {
    #[default]
    Exact,
    NearestIncrement {
        increment_minor: i64,
    },
}

impl CashRoundingPolicy {
    /// Round an exact cash due amount, returning `(rounded_cash_due_minor, rounding_delta_minor)`.
    /// Ties round away from zero. `increment_minor` must lie in `1..=100`.
    pub fn round_cash_due(self, exact_cash_due_minor: i64) -> Result<(i64, i64), Error> {
        match self {
            Self::Exact => Ok((exact_cash_due_minor, 0)),
            Self::NearestIncrement { increment_minor } => {
                if !(1..=100).contains(&increment_minor) {
                    return Err(Error::Invalid);
                }
                let due = i128::from(exact_cash_due_minor);
                let inc = i128::from(increment_minor);
                let remainder = due % inc;
                let rounded_i128 = if remainder.abs() * 2 >= inc {
                    due - remainder + due.signum() * inc
                } else {
                    due - remainder
                };
                let rounded = i64::try_from(rounded_i128)
                    .map_err(|_| Error::Arithmetic(ArithmeticError::Overflow))?;
                let delta = rounded
                    .checked_sub(exact_cash_due_minor)
                    .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;
                Ok((rounded, delta))
            }
        }
    }
}

/// Single proposed tender line in a split checkout settlement.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenderSplitEntry {
    pub tender_code: String,
    pub amount_minor: i64,
    pub external_ref: Option<String>,
    pub gift_card_digest: Option<[u8; 32]>,
    pub payment_id: u64,
}

impl fmt::Debug for TenderSplitEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let external_ref = self.external_ref.as_ref().map(|_| "<redacted>");
        let gift_card_digest = self.gift_card_digest.as_ref().map(|_| "<redacted>");
        f.debug_struct("TenderSplitEntry")
            .field("tender_code", &self.tender_code)
            .field("amount_minor", &self.amount_minor)
            .field("external_ref", &external_ref)
            .field("gift_card_digest", &gift_card_digest)
            .field("payment_id", &self.payment_id)
            .finish()
    }
}

/// Planned settlement result for a single tender entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitTenderAllocation {
    pub payment_id: u64,
    pub tender_code: String,
    pub kind: TenderKind,
    pub tendered_minor: i64,
    pub applied_minor: i64,
    pub change_minor: i64,
    pub rounding_delta_minor: i64,
}

/// Exact settlement plan preserving `order_gross_minor` without embedding cash rounding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitSettlementPlan {
    pub entries: Vec<SplitTenderAllocation>,
    pub order_gross_minor: i64,
    pub non_cash_applied_minor: i64,
    pub exact_cash_applied_minor: i64,
    pub cash_rounding_delta_minor: i64,
    pub cash_collected_minor: i64,
    pub change_minor: i64,
    pub remaining_due_minor: i64,
    pub is_fully_settled: bool,
}

fn checked_add(a: i64, b: i64) -> Result<i64, Error> {
    a.checked_add(b)
        .ok_or(Error::Arithmetic(ArithmeticError::Overflow))
}

fn checked_sub(a: i64, b: i64) -> Result<i64, Error> {
    a.checked_sub(b)
        .ok_or(Error::Arithmetic(ArithmeticError::Overflow))
}

/// Plan a full or partial split-tender settlement.
///
/// Non-cash entries always apply before cash so cash rounding applies at most once
/// to the remaining net cash settling portion, regardless of input slice order.
pub fn plan_split_settlement(
    order_gross_minor: i64,
    entries: &[TenderSplitEntry],
    catalog: &TenderCatalog,
    rounding: CashRoundingPolicy,
) -> Result<SplitSettlementPlan, Error> {
    if order_gross_minor < 0 {
        return Err(Error::Invalid);
    }
    // Validate rounding increment eagerly even when no cash entry is present.
    rounding.round_cash_due(0)?;

    let mut seen_payment_ids = HashSet::with_capacity(entries.len());
    let mut specs = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.payment_id == 0
            || !seen_payment_ids.insert(entry.payment_id)
            || entry.amount_minor < 0
        {
            return Err(Error::InvalidTender);
        }
        let spec = catalog
            .get(&entry.tender_code)
            .ok_or(Error::InvalidTender)?;
        if !spec.enabled {
            return Err(Error::InvalidTender);
        }
        validate_external_ref(spec.kind, entry.external_ref.as_deref())?;
        match spec.kind {
            TenderKind::GiftCard => {
                if entry.amount_minor == 0
                    || entry.gift_card_digest.is_none_or(|d| d == ZERO_DIGEST)
                {
                    return Err(Error::InvalidTender);
                }
            }
            TenderKind::Cash => {
                if entry.gift_card_digest.is_some() {
                    return Err(Error::InvalidTender);
                }
            }
            TenderKind::ExternalTerminal | TenderKind::Promo | TenderKind::ManualOther => {
                if entry.amount_minor == 0 || entry.gift_card_digest.is_some() {
                    return Err(Error::InvalidTender);
                }
            }
        }
        specs.push(spec);
    }

    let mut allocations: Vec<Option<SplitTenderAllocation>> = vec![None; entries.len()];
    let mut non_cash_applied_minor = 0_i64;
    for (idx, (entry, spec)) in entries.iter().zip(&specs).enumerate() {
        if spec.kind != TenderKind::Cash {
            non_cash_applied_minor = checked_add(non_cash_applied_minor, entry.amount_minor)?;
            if non_cash_applied_minor > order_gross_minor {
                return Err(Error::OverTender);
            }
            allocations[idx] = Some(SplitTenderAllocation {
                payment_id: entry.payment_id,
                tender_code: entry.tender_code.clone(),
                kind: spec.kind,
                tendered_minor: entry.amount_minor,
                applied_minor: entry.amount_minor,
                change_minor: 0,
                rounding_delta_minor: 0,
            });
        }
    }

    let mut remaining_exact_due = checked_sub(order_gross_minor, non_cash_applied_minor)?;
    let mut exact_cash_applied_minor = 0_i64;
    let mut cash_rounding_delta_minor = 0_i64;
    let mut cash_collected_minor = 0_i64;
    let mut change_minor = 0_i64;
    let mut rounding_applied = false;

    for (idx, (entry, spec)) in entries.iter().zip(&specs).enumerate() {
        if spec.kind != TenderKind::Cash {
            continue;
        }
        if remaining_exact_due == 0 {
            return Err(Error::OverTender);
        }
        let (rounded_due, candidate_delta) = if spec.cash_rounding_eligible && !rounding_applied {
            rounding.round_cash_due(remaining_exact_due)?
        } else {
            (remaining_exact_due, 0)
        };

        let (applied, collected, change, delta) = if entry.amount_minor >= rounded_due {
            let change = checked_sub(entry.amount_minor, rounded_due)?;
            if change > 0 && !spec.accepts_change {
                return Err(Error::OverTender);
            }
            let applied = remaining_exact_due;
            remaining_exact_due = 0;
            if spec.cash_rounding_eligible && !rounding_applied {
                rounding_applied = true;
            }
            (applied, rounded_due, change, candidate_delta)
        } else if entry.amount_minor > remaining_exact_due {
            return Err(Error::InsufficientTender);
        } else if entry.amount_minor == remaining_exact_due {
            remaining_exact_due = 0;
            (entry.amount_minor, entry.amount_minor, 0, 0)
        } else {
            if entry.amount_minor == 0 {
                return Err(Error::InvalidTender);
            }
            remaining_exact_due = checked_sub(remaining_exact_due, entry.amount_minor)?;
            (entry.amount_minor, entry.amount_minor, 0, 0)
        };

        exact_cash_applied_minor = checked_add(exact_cash_applied_minor, applied)?;
        cash_rounding_delta_minor = checked_add(cash_rounding_delta_minor, delta)?;
        cash_collected_minor = checked_add(cash_collected_minor, collected)?;
        change_minor = checked_add(change_minor, change)?;
        allocations[idx] = Some(SplitTenderAllocation {
            payment_id: entry.payment_id,
            tender_code: entry.tender_code.clone(),
            kind: spec.kind,
            tendered_minor: entry.amount_minor,
            applied_minor: applied,
            change_minor: change,
            rounding_delta_minor: delta,
        });
    }

    let resolved_entries = allocations.into_iter().flatten().collect();
    Ok(SplitSettlementPlan {
        entries: resolved_entries,
        order_gross_minor,
        non_cash_applied_minor,
        exact_cash_applied_minor,
        cash_rounding_delta_minor,
        cash_collected_minor,
        change_minor,
        remaining_due_minor: remaining_exact_due,
        is_fully_settled: remaining_exact_due == 0,
    })
}

/// Append-only audit record reclassifying a manual/cash/external tender without mutating captures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenderReclassification {
    pub id: u64,
    pub payment_id: u64,
    pub from_tender_code: String,
    pub to_tender_code: String,
    pub amount_minor: i64,
    pub reason: String,
    pub actor: u64,
    pub at_ms: i64,
}

/// Validate that a reclassification stays within eligible kinds and the original capture amount.
pub fn validate_reclassification(
    reclass: &TenderReclassification,
    original_capture_amount_minor: i64,
    already_reclassified_out_minor: i64,
    catalog: &TenderCatalog,
) -> Result<(), Error> {
    if reclass.id == 0
        || reclass.payment_id == 0
        || reclass.actor == 0
        || reclass.at_ms < 0
        || reclass.amount_minor <= 0
        || original_capture_amount_minor <= 0
        || already_reclassified_out_minor < 0
        || reclass.reason.trim().is_empty()
        || reclass.from_tender_code == reclass.to_tender_code
    {
        return Err(Error::Invalid);
    }
    let from = catalog
        .get(&reclass.from_tender_code)
        .ok_or(Error::InvalidTender)?;
    let to = catalog
        .get(&reclass.to_tender_code)
        .ok_or(Error::InvalidTender)?;
    if !from.reclassifiable
        || !to.reclassifiable
        || !is_reclassifiable_kind(from.kind)
        || !is_reclassifiable_kind(to.kind)
    {
        return Err(Error::NotReclassifiable);
    }
    if !to.enabled {
        return Err(Error::InvalidTender);
    }
    let cumulative = checked_add(already_reclassified_out_minor, reclass.amount_minor)?;
    if cumulative > original_capture_amount_minor {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// Settled capture input used when planning deterministic refund allocations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledCapture {
    pub payment_id: u64,
    pub tender_code: String,
    pub captured_minor: i64,
    pub refunded_minor: i64,
}

/// Planned refund share drawn from one original settled capture.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefundAllocation {
    pub capture_payment_id: u64,
    pub tender_code: String,
    pub amount_minor: i64,
}

/// Plan refund allocations ordered by `(refund_priority asc, payment_id asc)`.
pub fn plan_refund_tenders(
    captures: &[SettledCapture],
    refund_amount_minor: i64,
    catalog: &TenderCatalog,
) -> Result<Vec<RefundAllocation>, Error> {
    if refund_amount_minor <= 0 {
        return Err(Error::Invalid);
    }
    let mut seen = HashSet::with_capacity(captures.len());
    let mut candidates = Vec::with_capacity(captures.len());
    for capture in captures {
        if capture.payment_id == 0 || !seen.insert(capture.payment_id) {
            return Err(Error::InvalidTender);
        }
        if capture.captured_minor < 0
            || capture.refunded_minor < 0
            || capture.refunded_minor > capture.captured_minor
        {
            return Err(Error::Invalid);
        }
        let spec = catalog
            .get(&capture.tender_code)
            .ok_or(Error::InvalidTender)?;
        let available = checked_sub(capture.captured_minor, capture.refunded_minor)?;
        if available > 0 {
            candidates.push((spec.refund_priority, capture.payment_id, capture, available));
        }
    }
    candidates.sort_by_key(|(priority, payment_id, _, _)| (*priority, *payment_id));

    let mut remaining = refund_amount_minor;
    let mut allocations = Vec::new();
    for (_, _, capture, available) in candidates {
        if remaining == 0 {
            break;
        }
        let take = remaining.min(available);
        allocations.push(RefundAllocation {
            capture_payment_id: capture.payment_id,
            tender_code: capture.tender_code.clone(),
            amount_minor: take,
        });
        remaining = checked_sub(remaining, take)?;
    }
    if remaining > 0 {
        return Err(Error::InsufficientRefundable);
    }
    Ok(allocations)
}

/// Compute `(physical_cash_refunded_minor, refund_rounding_delta_minor)` for a
/// cash refund such that `physical = exact + delta`.
///
/// A full reversal unwinds the exact remaining collected cash
/// (`original_collected_cash_minor - cumulative_collected_refunded_before_minor`),
/// so e.g. `2c -> 0c`, `502c -> 500c`, and `503c -> 505c`. Partial refunds round
/// `exact_cash_refund_minor` via `policy.round_cash_due` clamped to
/// `[0, remaining_collected]`.
pub fn plan_cash_refund_rounding(
    policy: CashRoundingPolicy,
    exact_cash_refund_minor: i64,
    cumulative_exact_refunded_before_minor: i64,
    cumulative_collected_refunded_before_minor: i64,
    original_exact_cash_minor: i64,
    original_collected_cash_minor: i64,
) -> Result<(i64, i64), Error> {
    policy.round_cash_due(0)?;
    if exact_cash_refund_minor <= 0
        || cumulative_exact_refunded_before_minor < 0
        || cumulative_collected_refunded_before_minor < 0
        || original_exact_cash_minor <= 0
        || original_collected_cash_minor < 0
        || cumulative_collected_refunded_before_minor > original_collected_cash_minor
    {
        return Err(Error::Invalid);
    }
    let cumulative_exact_after = checked_add(
        cumulative_exact_refunded_before_minor,
        exact_cash_refund_minor,
    )?;
    if cumulative_exact_after > original_exact_cash_minor {
        return Err(Error::Invalid);
    }
    let remaining_collected = checked_sub(
        original_collected_cash_minor,
        cumulative_collected_refunded_before_minor,
    )?;
    let physical_cash_refunded_minor = if cumulative_exact_after == original_exact_cash_minor {
        remaining_collected
    } else {
        let (rounded, _) = policy.round_cash_due(exact_cash_refund_minor)?;
        rounded.clamp(0, remaining_collected)
    };
    let refund_rounding_delta_minor =
        checked_sub(physical_cash_refunded_minor, exact_cash_refund_minor)?;
    Ok((physical_cash_refunded_minor, refund_rounding_delta_minor))
}
