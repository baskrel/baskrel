use crate::{BuyerContext, BuyerOrder, Currency, Error, PurchaseRef, Tx, buyer_order};
use baskrel_cart::{Applied, Kind, Quote};
use baskrel_orders::payments::{Kind as Tender, Outcome};
use baskrel_orders::{Action, Adjustment, Totals};
use baskrel_values::{Money, Quantity};
use std::collections::BTreeMap;

#[derive(Debug, PartialEq, Eq)]
pub struct BuyerParcel {
    pub shipped_ms: i64,
    pub carrier: String,
    pub tracking_number: Option<String>,
    pub items: BTreeMap<u64, Quantity<i64>>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BuyerStatus {
    pub order: BuyerOrder,
    pub captured_minor: i64,
    pub refunded_minor: i64,
    pub pending_capture: bool,
    pub pending_refund: bool,
    pub parcels: Vec<BuyerParcel>,
    /// Customer-visible messages by recording time, including store pickup updates.
    pub notes: Vec<(i64, String)>,
}

#[derive(Debug)]
pub struct BuyerDetail<C> {
    pub status: BuyerStatus,
    pub original: BuyerQuote<C>,
    /// In committed revision order. Credits identify reduced or replaced lines.
    pub changes: Vec<BuyerRevision<C>>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BuyerQuote<C> {
    pub totals: baskrel_cart::Totals<C>,
    pub fixed_coupon: Option<Money<C>>,
    pub lines: Vec<BuyerLine<C>>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BuyerLine<C> {
    pub id: u64,
    pub label: Option<crate::PurchaseLabel>,
    pub choices: Vec<(String, String)>,
    pub item: BuyerItem<C>,
    pub discount: Money<C>,
    pub assessment: baskrel_tax::Assessment<C>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BuyerItem<C> {
    Merchandise {
        unit_price: Money<C>,
        quantity: Quantity<i64>,
    },
    Shipping(Money<C>),
    Fee(Money<C>),
}

#[derive(Debug)]
pub struct BuyerRevision<C> {
    pub at_ms: i64,
    pub change: BuyerChange<C>,
    pub credits: Vec<Adjustment<C, i64>>,
    pub totals: Totals<C>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BuyerChange<C> {
    Added(BuyerQuote<C>),
    Substituted(BuyerQuote<C>),
    Reduced,
    ChargeCredited,
    Returned,
    Completed,
    Cancelled,
    CaptureRequested(Money<C>),
    RefundRequested(Money<C>),
    CaptureDeclined,
    RefundDeclined,
    Paid(Money<C>),
    Refunded(Money<C>),
}

#[derive(Default)]
struct Descriptions {
    labels: BTreeMap<u64, crate::PurchaseLabel>,
    choices: BTreeMap<u64, Vec<(String, String)>>,
}

impl Descriptions {
    fn project<C: Copy>(&mut self, quote: &Quote<C, i64>) -> BuyerQuote<C> {
        let lines = quote
            .lines
            .iter()
            .map(|line| BuyerLine {
                id: line.id,
                label: self.labels.remove(&line.id),
                choices: self.choices.remove(&line.id).unwrap_or_default(),
                item: match line.kind {
                    Kind::Product {
                        unit_price,
                        quantity,
                        ..
                    }
                    | Kind::Custom {
                        unit_price,
                        quantity,
                        ..
                    } => BuyerItem::Merchandise {
                        unit_price: unit_price.price,
                        quantity,
                    },
                    Kind::Shipping(value) => BuyerItem::Shipping(value),
                    Kind::Fee(value) => BuyerItem::Fee(value),
                },
                discount: line.discount,
                assessment: line.assessment.clone(),
            })
            .collect();
        BuyerQuote {
            lines,
            totals: quote.totals,
            fixed_coupon: match quote.promotion {
                Applied::Fixed(amount) => Some(amount),
                _ => None,
            },
        }
    }
}

/// An invalid or revoked membership returns `Error::Unauthorized`. Within
/// an authorized context, missing and out-of-scope purchases return `Ok(None)`.
pub async fn buyer_status(
    tx: &mut Tx<'_>,
    session: impl Into<BuyerContext>,
    reference: PurchaseRef<'_>,
) -> Result<Option<BuyerStatus>, Error> {
    let session = session.into();
    let Some(order) = buyer_order(tx, session, reference).await? else {
        return Ok(None);
    };
    // Recheck visibility and totals after waiting for edits or reassignment.
    crate::lock_order(tx, order.order_id).await?;
    let Some(order) =
        crate::buyers::authorized_summary(tx, session, PurchaseRef::Id(order.order_id)).await?
    else {
        return Ok(None);
    };
    let notes = sqlx::query_as(
        "SELECT recorded_ms, body FROM baskrel_orders.notes
        WHERE order_id=$1 AND visibility='customer_visible' AND scrubbed_at_ms IS NULL
        ORDER BY recorded_ms, note_id",
    )
    .bind(order.order_id)
    .fetch_all(&mut **tx)
    .await?;
    let parcels = crate::list_shipments(tx, order.order_id)
        .await?
        .into_iter()
        .map(|s| BuyerParcel {
            shipped_ms: s.stamp.at_ms,
            carrier: s.carrier,
            tracking_number: (s.tracking_number != crate::privacy::REDACTED)
                .then_some(s.tracking_number),
            items: s.items,
        })
        .collect();
    Ok(Some(BuyerStatus {
        captured_minor: order.captured_minor,
        refunded_minor: order.refunded_minor,
        pending_capture: order.has_pending_capture,
        pending_refund: order.has_pending_refund,
        order: crate::buyers::project(order),
        notes,
        parcels,
    }))
}

/// Replay the authorized purchase using its recorded currency and stored unit IDs.
pub async fn buyer_detail<C: Currency>(
    tx: &mut Tx<'_>,
    session: impl Into<BuyerContext>,
    reference: PurchaseRef<'_>,
    currency: C,
) -> Result<Option<BuyerDetail<C>>, Error> {
    let Some(status) = buyer_status(tx, session, reference).await? else {
        return Ok(None);
    };
    let id = status.order.order_id;
    let order = crate::load::<_, i64>(tx, id, currency).await?;
    let through = i64::try_from(order.history().len()).map_err(|_| Error::Invalid)?;
    let mut descriptions = Descriptions::default();
    for (_, label) in crate::purchase_labels(tx, id, through).await? {
        descriptions.labels.insert(label.line_id, label);
    }
    for (_, line, choice) in crate::line_history(tx, id, through).await? {
        descriptions.choices.insert(
            line,
            choice
                .display
                .into_iter()
                .map(|(_, key, value)| (key, value))
                .collect(),
        );
    }
    let original = descriptions.project(order.original());
    let mut changes = Vec::new();
    for revision in order.history() {
        let change = match &revision.action {
            Action::Add {
                quote,
                replace: Some(_),
                ..
            } => BuyerChange::Substituted(descriptions.project(quote)),
            Action::Add { quote, .. } => BuyerChange::Added(descriptions.project(quote)),
            Action::Reduce { .. } => BuyerChange::Reduced,
            Action::CreditCharge { .. } => BuyerChange::ChargeCredited,
            Action::Return { .. } => BuyerChange::Returned,
            Action::Cancel(_) => BuyerChange::Cancelled,
            Action::Complete => BuyerChange::Completed,
            Action::Payment(payment) => match payment.kind {
                Tender::Capture => BuyerChange::Paid(payment.amount),
                Tender::Refund { .. } => BuyerChange::Refunded(payment.amount),
            },
            Action::RequestCapture(attempt) => BuyerChange::CaptureRequested(attempt.amount),
            Action::RequestRefund { attempt, .. } => BuyerChange::RefundRequested(attempt.amount),
            Action::ResolveCapture(result) => match result.outcome {
                Outcome::Declined => BuyerChange::CaptureDeclined,
                Outcome::Captured { .. } => BuyerChange::Paid(result.attempt.amount),
                Outcome::Refunded { .. } => return Err(Error::Invalid),
            },
            Action::ResolveRefund { result, .. } => match result.outcome {
                Outcome::Declined => BuyerChange::RefundDeclined,
                Outcome::Refunded { .. } => BuyerChange::Refunded(result.attempt.amount),
                Outcome::Captured { .. } => return Err(Error::Invalid),
            },
        };
        changes.push(BuyerRevision {
            at_ms: revision.stamp.at_ms,
            change,
            credits: revision.credits.clone(),
            totals: revision.totals,
        });
    }
    Ok(Some(BuyerDetail {
        status,
        original,
        changes,
    }))
}
