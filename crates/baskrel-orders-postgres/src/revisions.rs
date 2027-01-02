use super::{
    Currency, Error, LineChoices, StockComponent, Tx, choices, is_bundle_line, load_backfilled,
    load_stock_components, metadata::has_bundle_declaration, quote, summary::ProjectedColumns,
};
use baskrel_cart::Kind as LineKind;
#[cfg(feature = "payments")]
use baskrel_orders::payments::{Kind, Resolution};
use baskrel_orders::{Action, Order, Reason, Stamp};
use baskrel_values::{Money, Quantity};
use sqlx::{Row, postgres::PgRow};

#[derive(Debug)]
pub struct Command<C, U> {
    /// Unique within this order. Retries keep the payload, actor and expected revision.
    pub id: i64,
    pub expected: usize,
    pub stamp: Stamp,
    pub action: Action<C, U>,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub revision: i64,
    pub replayed: bool,
}

fn reason_name(reason: Reason) -> &'static str {
    match reason {
        Reason::OutOfStock => "missing",
        Reason::CustomerRequest => "customer",
        Reason::Correction => "correction",
    }
}

fn reason(row: &PgRow) -> Result<Reason, Error> {
    match row.try_get::<&str, _>("reason")? {
        "missing" => Ok(Reason::OutOfStock),
        "customer" => Ok(Reason::CustomerRequest),
        "correction" => Ok(Reason::Correction),
        _ => Err(Error::Invalid),
    }
}

fn line<U: From<i64>>(row: &PgRow) -> Result<(u64, Quantity<U>), Error> {
    let id = row
        .try_get::<&str, _>("line_id")?
        .parse()
        .map_err(|_| Error::Invalid)?;
    let unit = U::from(row.try_get::<i64, _>("unit")?);
    Ok((
        id,
        Quantity {
            unit,
            thousandths: row.try_get("quantity")?,
        },
    ))
}

async fn action<C: Currency, U: Copy + Eq + From<i64>>(
    tx: &mut Tx<'_>,
    row: &PgRow,
    id: i64,
    revision: i64,
    currency: C,
) -> Result<Action<C, U>, Error> {
    Ok(match row.try_get::<&str, _>("kind")? {
        "reduce" => {
            let (line_id, quantity) = line(row)?;
            Action::Reduce {
                line_id,
                quantity,
                reason: reason(row)?,
            }
        }
        "return" => {
            let (line_id, quantity) = line(row)?;
            Action::Return { line_id, quantity }
        }
        "credit_charge" => {
            let line_id = row
                .try_get::<&str, _>("line_id")?
                .parse()
                .map_err(|_| Error::Invalid)?;
            let amount_minor: i64 = row.try_get("amount_minor")?;
            Action::CreditCharge {
                line_id,
                amount: Money::from_minor(amount_minor, currency),
                reason: reason(row)?,
            }
        }
        "add" => Action::Add {
            quote: Box::new(quote::load(tx, id, revision, currency).await?),
            replace: row
                .try_get::<Option<&str>, _>("line_id")?
                .map(|_| line(row))
                .transpose()?,
            reason: reason(row)?,
        },
        "cancel" => Action::Cancel(reason(row)?),
        "complete" => Action::Complete,
        #[cfg(feature = "payments")]
        "request_refund" => {
            let (Kind::Refund { capture_id }, attempt) =
                baskrel_payments_postgres::load_payment_attempt(
                    tx,
                    id,
                    revision,
                    currency.code(),
                    currency,
                )
                .await
                .map_err(Error::Payment)?
            else {
                return Err(Error::Invalid);
            };
            Action::RequestRefund {
                capture_id,
                attempt,
            }
        }
        #[cfg(feature = "payments")]
        "resolve_refund" => {
            let (Kind::Refund { capture_id }, result) =
                baskrel_payments_postgres::load_payment_resolution(
                    tx,
                    id,
                    revision,
                    currency.code(),
                    currency,
                )
                .await
                .map_err(Error::Payment)?
            else {
                return Err(Error::Invalid);
            };
            Action::ResolveRefund { capture_id, result }
        }
        #[cfg(feature = "payments")]
        "request_capture" => Action::RequestCapture(
            baskrel_payments_postgres::load_attempt(tx, id, revision, currency.code(), currency)
                .await
                .map_err(Error::Payment)?,
        ),
        #[cfg(feature = "payments")]
        "resolve_capture" => Action::ResolveCapture(
            baskrel_payments_postgres::load_resolution(tx, id, revision, currency.code(), currency)
                .await
                .map_err(Error::Payment)?,
        ),
        #[cfg(feature = "payments")]
        "payment" => Action::Payment(
            baskrel_payments_postgres::load(tx, id, revision, currency.code(), currency)
                .await
                .map_err(Error::Payment)?,
        ),
        _ => return Err(Error::Invalid),
    })
}

pub(super) async fn replay<C: Currency, U: Copy + Eq + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    order: &mut Order<C, U>,
) -> Result<(), Error> {
    let count: i64 =
        sqlx::query_scalar("SELECT revision FROM baskrel_orders.orders WHERE order_id=$1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    let rows=sqlx::query("SELECT revision,actor,recorded_ms,kind,reason,line_id::text AS line_id,quantity,unit,amount_minor,net,tax,gross
        FROM baskrel_orders.revisions WHERE order_id=$1 ORDER BY revision").bind(id).fetch_all(&mut **tx).await?;
    if usize::try_from(count).ok() != Some(rows.len()) {
        return Err(Error::Invalid);
    }
    let mut grouped = None;
    for (expected, row) in rows.iter().enumerate() {
        let revision: i64 = row.try_get("revision")?;
        if revision != expected as i64 + 1 {
            return Err(Error::Invalid);
        }
        let stamp = Stamp {
            actor: row.try_get::<i64, _>("actor")? as u64,
            at_ms: row.try_get("recorded_ms")?,
        };
        let change = action(tx, row, id, revision, currency).await?;
        if let Action::Return { line_id, .. } = &change
            && matches!(
                order.line_kind(*line_id)?,
                LineKind::Custom {
                    returnable: false,
                    ..
                }
            )
        {
            if grouped.is_none() {
                let original = quote::load(tx, id, 0, currency).await?;
                grouped = crate::grouped::verified_history(tx, id, currency, &original).await?;
            }
            let receipt = &grouped.as_ref().ok_or(Error::Invalid)?.receipt;
            let saved: String = sqlx::query_scalar(
                "SELECT target FROM baskrel_orders.grouped_returns
                 WHERE order_id=$1 AND revision=$2",
            )
            .bind(id)
            .bind(revision)
            .fetch_one(&mut **tx)
            .await?;
            let target = serde_json::from_str(&saved).map_err(|_| Error::Invalid)?;
            order.return_grouped(expected, stamp, receipt, target)?;
            if order
                .history()
                .last()
                .is_none_or(|event| event.action != change)
            {
                return Err(Error::Invalid);
            }
        } else {
            order.apply(expected, stamp, change)?;
        }
        let totals = order.totals();
        if order.history().len() != expected + 1
            || (totals.net.minor, totals.tax.minor, totals.gross.minor)
                != (
                    row.try_get("net")?,
                    row.try_get("tax")?,
                    row.try_get("gross")?,
                )
        {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

struct RevisionRow {
    kind: &'static str,
    reason: Option<Reason>,
    line_id: Option<String>,
    quantity: Option<i64>,
    unit: Option<i64>,
    amount_minor: Option<i64>,
}

impl RevisionRow {
    fn plain(kind: &'static str, reason: Option<Reason>) -> Self {
        Self {
            kind,
            reason,
            line_id: None,
            quantity: None,
            unit: None,
            amount_minor: None,
        }
    }

    fn with_item<U: Copy + Into<i64>>(
        kind: &'static str,
        reason: Option<Reason>,
        item: Option<(u64, Quantity<U>)>,
    ) -> Self {
        Self {
            kind,
            reason,
            line_id: item.map(|(id, _)| id.to_string()),
            quantity: item.map(|(_, q)| q.thousandths),
            unit: item.map(|(_, q)| q.unit.into()),
            amount_minor: None,
        }
    }
}

async fn insert_revision<C: Currency, U: Copy + Eq>(
    tx: &mut Tx<'_>,
    id: i64,
    command: i64,
    order: &Order<C, U>,
    projected: ProjectedColumns,
    fields: RevisionRow,
) -> Result<i64, Error> {
    let revision = i64::try_from(order.history().len()).map_err(|_| Error::Invalid)?;
    let event = order.history().last().ok_or(Error::Invalid)?;
    sqlx::query("INSERT INTO baskrel_orders.revisions
        (order_id,revision,command_id,actor,recorded_ms,kind,reason,line_id,quantity,unit,amount_minor,net,tax,gross)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8::text::numeric,$9,$10,$11,$12,$13,$14)")
        .bind(id).bind(revision).bind(command)
        .bind(i64::try_from(event.stamp.actor).map_err(|_|Error::Invalid)?)
        .bind(event.stamp.at_ms).bind(fields.kind).bind(fields.reason.map(reason_name))
        .bind(fields.line_id).bind(fields.quantity).bind(fields.unit).bind(fields.amount_minor)
        .bind(event.totals.net.minor).bind(event.totals.tax.minor).bind(event.totals.gross.minor)
        .execute(&mut **tx).await?;
    let changed = sqlx::query(
        "UPDATE baskrel_orders.orders
         SET revision = $2,
             summary_revision = $2,
             status = $4,
             updated_ms = $5,
             completed_ms = $6,
             cancelled_ms = $7,
             net_minor = $8,
             tax_minor = $9,
             gross_minor = $10,
             captured_minor = $11,
             refunded_minor = $12,
             net_captured_minor = $13,
             balance_minor = $14,
             has_pending_capture = $15,
             has_pending_refund = $16,
             line_count = $17
         WHERE order_id = $1 AND revision = $3 AND summary_revision = $3",
    )
    .bind(id)
    .bind(revision)
    .bind(revision - 1)
    .bind(projected.status)
    .bind(projected.updated_ms)
    .bind(projected.completed_ms)
    .bind(projected.cancelled_ms)
    .bind(projected.net_minor)
    .bind(projected.tax_minor)
    .bind(projected.gross_minor)
    .bind(projected.captured_minor)
    .bind(projected.refunded_minor)
    .bind(projected.net_captured_minor)
    .bind(projected.balance_minor)
    .bind(projected.has_pending_capture)
    .bind(projected.has_pending_refund)
    .bind(projected.line_count)
    .execute(&mut **tx)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Stale);
    }
    Ok(revision)
}

pub(super) async fn append<C: Currency, U: Copy + Eq + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    command: i64,
    order: &Order<C, U>,
) -> Result<i64, Error> {
    let revision = i64::try_from(order.history().len()).map_err(|_| Error::Invalid)?;
    let event = order.history().last().ok_or(Error::Invalid)?;
    let projected = ProjectedColumns::from_summary(&order.summary()?)?;
    let fields = match &event.action {
        Action::Reduce {
            line_id,
            quantity,
            reason,
        } => RevisionRow::with_item("reduce", Some(*reason), Some((*line_id, *quantity))),
        Action::Return { line_id, quantity } => {
            RevisionRow::with_item("return", None, Some((*line_id, *quantity)))
        }
        Action::CreditCharge {
            line_id,
            amount,
            reason,
        } => RevisionRow {
            kind: "credit_charge",
            reason: Some(*reason),
            line_id: Some(line_id.to_string()),
            quantity: None,
            unit: None,
            amount_minor: Some(amount.minor),
        },
        Action::Cancel(reason) => RevisionRow::plain("cancel", Some(*reason)),
        Action::Complete => RevisionRow::plain("complete", None),
        Action::Add {
            quote,
            replace,
            reason,
        } => {
            quote::save(tx, id, revision, quote).await?;
            RevisionRow::with_item("add", Some(*reason), *replace)
        }
        #[cfg(feature = "payments")]
        Action::RequestCapture(_) | Action::RequestRefund { .. } => {
            let (kind, request) = event.action.payment_request().ok_or(Error::Invalid)?;
            baskrel_payments_postgres::start_payment(
                tx,
                id,
                revision,
                event.totals.gross.currency.code(),
                kind,
                request,
            )
            .await
            .map_err(Error::Payment)?;
            if matches!(kind, Kind::Refund { .. }) {
                baskrel_payments_postgres::seed_attempt_inquiry(tx, request.id, event.stamp.at_ms)
                    .await
                    .map_err(Error::Payment)?;
            }
            let name = match kind {
                Kind::Capture => "request_capture",
                Kind::Refund { .. } => "request_refund",
            };
            RevisionRow::plain(name, None)
        }
        #[cfg(feature = "payments")]
        Action::ResolveCapture(_) | Action::ResolveRefund { .. } => {
            let (kind, result) = event.action.payment_resolution().ok_or(Error::Invalid)?;
            baskrel_payments_postgres::resolve_payment(
                tx,
                id,
                revision,
                event.totals.gross.currency.code(),
                kind,
                result,
            )
            .await
            .map_err(Error::Payment)?;
            let name = match kind {
                Kind::Capture => "resolve_capture",
                Kind::Refund { .. } => "resolve_refund",
            };
            RevisionRow::plain(name, None)
        }
        #[cfg(feature = "payments")]
        Action::Payment(payment) => {
            baskrel_payments_postgres::record(
                tx,
                id,
                revision,
                event.totals.gross.currency.code(),
                *payment,
            )
            .await
            .map_err(Error::Payment)?;
            RevisionRow::plain("payment", None)
        }
        #[cfg(not(feature = "payments"))]
        Action::Payment(_)
        | Action::RequestCapture(_)
        | Action::ResolveCapture(_)
        | Action::RequestRefund { .. }
        | Action::ResolveRefund { .. } => {
            return Err(Error::Invalid);
        }
    };
    insert_revision(tx, id, command, order, projected, fields).await
}

pub(super) fn quote_revision_and_quantity<C: Copy + Eq, U: Copy + Eq>(
    order: &Order<C, U>,
    line_id: u64,
) -> Result<(i64, Quantity<U>), Error> {
    let quantity_of = |kind: LineKind<C, U>| match kind {
        LineKind::Product { quantity, .. } | LineKind::Custom { quantity, .. } => Some(quantity),
        LineKind::Shipping(_) | LineKind::Fee(_) => None,
    };
    if let Some(line) = order.original().lines.iter().find(|l| l.id == line_id) {
        return Ok((0, quantity_of(line.kind).ok_or(Error::Invalid)?));
    }
    for (idx, revision) in order.history().iter().enumerate() {
        if let Action::Add { quote, .. } = &revision.action
            && let Some(line) = quote.lines.iter().find(|l| l.id == line_id)
        {
            let rev = i64::try_from(idx + 1).map_err(|_| Error::Invalid)?;
            return Ok((rev, quantity_of(line.kind).ok_or(Error::Invalid)?));
        }
    }
    Err(Error::Order(baskrel_orders::Error::Line))
}

pub(super) async fn ensure_ordinary_return_allowed<U: Copy + Eq>(
    tx: &mut Tx<'_>,
    id: i64,
    quote_revision: i64,
    line_id: u64,
    original_quantity: Quantity<U>,
) -> Result<Option<StockComponent>, Error> {
    let components: Vec<_> = load_stock_components(tx, id, quote_revision)
        .await?
        .into_iter()
        .filter(|component| component.line_id == line_id)
        .collect();
    if !components.is_empty() {
        if !has_bundle_declaration(tx, id, quote_revision).await?
            || is_bundle_line(tx, id, quote_revision, line_id).await?
            || components.len() != 1
            || components[0].quantity_thousandths != original_quantity.thousandths
        {
            return Err(Error::Invalid);
        }
        return Ok(Some(components[0]));
    }
    if is_bundle_line(tx, id, quote_revision, line_id).await? {
        return Err(Error::Invalid);
    }
    Ok(None)
}

/// Lock the header before checking idempotency. A replay returns the original
/// revision even if other commands have committed in the meantime.
pub async fn apply<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    command: Command<C, U>,
) -> Result<Receipt, Error> {
    let lines = plain_addition(&command);
    apply_selected(tx, id, currency, command, &lines).await
}

fn plain_addition<C: Copy, U: Copy>(command: &Command<C, U>) -> LineChoices {
    match &command.action {
        Action::Add { quote, .. } => choices::plain(quote),
        _ => LineChoices::new(),
    }
}

/// Classify only the new quote on an addition. Other actions take an empty map.
pub async fn apply_selected<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    command: Command<C, U>,
    lines: &LineChoices,
) -> Result<Receipt, Error> {
    apply_described(tx, id, currency, command, lines, &[]).await
}

/// Supply labels and choices only for merchandise introduced by this addition.
pub async fn apply_described<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    command: Command<C, U>,
    lines: &LineChoices,
    labels: &[crate::PurchaseLabel],
) -> Result<Receipt, Error> {
    if !labels.is_empty() && !matches!(command.action, Action::Add { .. }) {
        return Err(Error::Invalid);
    }
    let order = load_backfilled(tx, id, currency).await?;
    if let Action::Return { line_id, .. } = command.action {
        if !lines.is_empty() {
            return Err(Error::Invalid);
        }
        if let Some(revision) = check_replay(tx, id, &order, &command).await? {
            return Ok(Receipt {
                revision,
                replayed: true,
            });
        }
        if let Ok((quote_revision, original_quantity)) =
            quote_revision_and_quantity(&order, line_id)
        {
            ensure_ordinary_return_allowed(tx, id, quote_revision, line_id, original_quantity)
                .await?;
        }
    }
    apply_locked_selected(tx, id, order, command, lines, labels).await
}

/// Reconcile a verified provider fact against the latest locked order.
/// Status lookups and callbacks may carry different transport command IDs.
/// Repeated evidence returns its original receipt even after subsequent edits.
#[cfg(feature = "payments")]
pub async fn reconcile<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    command: i64,
    stamp: Stamp,
    result: baskrel_orders::payments::Resolution<C>,
) -> Result<Receipt, Error> {
    reconcile_payment::<C, U>(tx, id, command, stamp, Kind::Capture, result).await
}

/// Resolve only evidence explicitly linked to the requested capture.
#[cfg(feature = "payments")]
pub async fn reconcile_refund<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    command: i64,
    stamp: Stamp,
    capture_id: u64,
    result: Resolution<C>,
) -> Result<Receipt, Error> {
    reconcile_payment::<C, U>(tx, id, command, stamp, Kind::Refund { capture_id }, result).await
}

#[cfg(feature = "payments")]
async fn reconcile_payment<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    command: i64,
    stamp: Stamp,
    kind: Kind,
    result: Resolution<C>,
) -> Result<Receipt, Error> {
    let order: Order<C, U> = load_backfilled(tx, id, result.attempt.amount.currency).await?;
    for (index, revision) in order.history().iter().enumerate() {
        if let Some((prior_kind, saved)) = revision.action.payment_resolution()
            && saved.attempt.id == result.attempt.id
        {
            if kind != prior_kind || *saved != result {
                return Err(Error::Conflict);
            }
            return Ok(Receipt {
                revision: index as i64 + 1,
                replayed: true,
            });
        }
    }
    let expected = order.history().len();
    apply_locked(
        tx,
        id,
        order,
        Command {
            id: command,
            expected,
            stamp,
            action: match kind {
                Kind::Capture => Action::ResolveCapture(result),
                Kind::Refund { capture_id } => Action::ResolveRefund { capture_id, result },
            },
        },
    )
    .await
}

/// Lock the order row before touching `baskrel_payments`, snapshot its current
/// gross total and revision (`order.history().len()`), and record a pending
/// `authorize` operation.
///
/// Returns `Ok(true)` when newly inserted, `Ok(false)` on an identical replay
/// for `operation_id`, `Err(Error::Invalid)` when the order does not exist,
/// `Err(Error::Order(baskrel_orders::Error::State))` for fresh authorizations
/// on non-`Open` (`Cancelled` or `Completed`) orders without reserving payment
/// identities or inserting an operation, and
/// `Err(Error::Payment(baskrel_payments_postgres::Error::Conflict))` on any
/// mismatch for an existing `operation_id` (including when a later order
/// revision changed status, gross, or revision).
#[cfg(feature = "payments")]
#[allow(clippy::too_many_arguments)]
pub async fn request_authorize<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    order_id: i64,
    currency: C,
    operation_id: u64,
    account: &str,
    amount: Money<C>,
    provider_order_id: &str,
    requested_ms: i64,
    expires_ms: i64,
) -> Result<bool, Error> {
    crate::lock_order(tx, order_id).await?;
    let order: Order<C, U> = load_backfilled(tx, order_id, currency).await?;
    if order.status() != baskrel_orders::Status::Open {
        if operation_id == 0 {
            return Err(Error::Payment(baskrel_payments_postgres::Error::Invalid));
        }
        if !baskrel_payments_postgres::has_authorization_operation(tx, operation_id)
            .await
            .map_err(Error::Payment)?
        {
            return Err(Error::Order(baskrel_orders::Error::State));
        }
    }
    let order_gross = order.totals().gross;
    let order_revision = i64::try_from(order.history().len()).map_err(|_| Error::Invalid)?;
    baskrel_payments_postgres::start_authorize(
        tx,
        order_id,
        operation_id,
        account,
        currency.code(),
        amount,
        order_gross,
        order_revision,
        provider_order_id,
        requested_ms,
        expires_ms,
    )
    .await
    .map_err(Error::Payment)
}

/// Lock the order, validate `Action::RequestCapture` against the current order
/// and the open authorization's over-capture policy, record the linked capture
/// attempt, and append the order revision atomically. Exact retries verify the
/// stored authorization link matches `authorization_id`.
#[cfg(feature = "payments")]
pub async fn request_capture_from_authorization<
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    authorization_id: u64,
    policy: baskrel_payments::OverCapturePolicy,
    command: Command<C, U>,
) -> Result<Receipt, Error> {
    let Action::RequestCapture(attempt) = command.action.clone() else {
        return Err(Error::Invalid);
    };
    let mut order: Order<C, U> = load_backfilled(tx, id, currency).await?;
    if let Some(revision) = check_replay(tx, id, &order, &command).await? {
        let linked = baskrel_payments_postgres::authorization_for_payment(tx, attempt.id)
            .await
            .map_err(Error::Payment)?;
        if linked != Some(authorization_id) {
            return Err(Error::Conflict);
        }
        return Ok(Receipt {
            revision,
            replayed: true,
        });
    }
    if order.history().len() != command.expected {
        return Err(Error::Stale);
    }
    let order_gross = order.totals().gross;
    let order_revision = i64::try_from(order.history().len()).map_err(|_| Error::Invalid)?;
    let order_net_captured = order.net_captured();
    order.apply(command.expected, command.stamp, command.action)?;
    if order.history().len() == command.expected {
        return Err(Error::Conflict);
    }
    let revision = i64::try_from(order.history().len()).map_err(|_| Error::Invalid)?;
    let projected = ProjectedColumns::from_summary(&order.summary()?)?;
    baskrel_payments_postgres::start_capture_from_authorization(
        tx,
        id,
        revision,
        currency.code(),
        authorization_id,
        &attempt,
        order_gross,
        order_revision,
        order_net_captured,
        policy,
        command.stamp.at_ms,
    )
    .await
    .map_err(Error::Payment)?;
    let recorded = insert_revision(
        tx,
        id,
        command.id,
        &order,
        projected,
        RevisionRow::plain("request_capture", None),
    )
    .await?;
    Ok(Receipt {
        revision: recorded,
        replayed: false,
    })
}

pub(super) async fn check_replay<C: Currency, U: Copy + Eq>(
    tx: &mut Tx<'_>,
    id: i64,
    order: &Order<C, U>,
    command: &Command<C, U>,
) -> Result<Option<i64>, Error> {
    let prior: Option<i64> = sqlx::query_scalar(
        "SELECT revision FROM baskrel_orders.revisions WHERE order_id=$1 AND command_id=$2",
    )
    .bind(id)
    .bind(command.id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(revision) = prior else {
        return Ok(None);
    };
    let index = (revision - 1) as usize;
    let saved = order.history().get(index).ok_or(Error::Invalid)?;
    if let Action::Return { line_id, .. } = &saved.action
        && matches!(
            order.line_kind(*line_id)?,
            LineKind::Custom {
                returnable: false,
                ..
            }
        )
    {
        return Err(Error::Conflict);
    }
    let same_action = match (&saved.action, &command.action) {
        (
            Action::Add {
                quote: old,
                replace,
                reason,
            },
            Action::Add {
                quote: new,
                replace: new_replace,
                reason: new_reason,
            },
        ) => replace == new_replace && reason == new_reason && quote::matches_replay(old, new),
        _ => saved.action == command.action,
    };
    if command.expected != index || saved.stamp.actor != command.stamp.actor || !same_action {
        return Err(Error::Conflict);
    }
    Ok(Some(revision))
}

#[cfg(any(feature = "inventory", feature = "payments"))]
pub(super) async fn apply_locked<C: Currency, U: Copy + Eq + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    order: Order<C, U>,
    command: Command<C, U>,
) -> Result<Receipt, Error> {
    let lines = plain_addition(&command);
    apply_locked_selected(tx, id, order, command, &lines, &[]).await
}

async fn apply_locked_selected<C: Currency, U: Copy + Eq + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    mut order: Order<C, U>,
    command: Command<C, U>,
    lines: &LineChoices,
    labels: &[crate::PurchaseLabel],
) -> Result<Receipt, Error> {
    if let Action::Add { quote, .. } = &command.action {
        choices::validate(quote, lines)?;
    } else if !lines.is_empty() {
        return Err(Error::Invalid);
    }
    if let Some(revision) = check_replay(tx, id, &order, &command).await? {
        if matches!(command.action, Action::Add { .. }) {
            choices::check_replay(tx, id, revision, lines).await?;
            crate::labels::record(tx, id, revision, lines, labels, true).await?;
        }
        return Ok(Receipt {
            revision,
            replayed: true,
        });
    }
    if order.history().len() != command.expected {
        return Err(Error::Stale);
    }
    if let Action::Reduce { line_id, .. }
    | Action::Return { line_id, .. }
    | Action::Add {
        replace: Some((line_id, _)),
        ..
    } = command.action
    {
        let grouped: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_orders.grouped_lines
             WHERE order_id=$1 AND line_id=$2::text::numeric)",
        )
        .bind(id)
        .bind(line_id.to_string())
        .fetch_one(&mut **tx)
        .await?;
        if grouped {
            return Err(Error::Invalid);
        }
    }
    order.apply(command.expected, command.stamp, command.action)?;
    if order.history().len() == command.expected {
        return Err(Error::Conflict);
    }
    let revision = append(tx, id, command.id, &order).await?;
    choices::save(tx, id, revision, lines).await?;
    crate::labels::record(tx, id, revision, lines, labels, false).await?;
    Ok(Receipt {
        revision,
        replayed: false,
    })
}

#[cfg(feature = "inventory")]
pub(super) async fn apply_stock_edit<C: Currency, U: Copy + Eq + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    order: Order<C, U>,
    command: Command<C, U>,
    lines: &LineChoices,
    labels: &[crate::PurchaseLabel],
    add: Quantity<baskrel_inventory_postgres::Key>,
) -> Result<Receipt, Error> {
    let receipt = apply_locked_selected(tx, id, order, command, lines, labels).await?;
    if !receipt.replayed {
        let component = StockComponent {
            line_id: *lines.keys().next().ok_or(Error::Invalid)?,
            location_id: add.unit.location,
            variant_id: add.unit.variant,
            quantity_thousandths: add.thousandths,
        };
        crate::save_stock_components_classified(tx, id, receipt.revision, &[component], &[])
            .await?;
    }
    Ok(receipt)
}
