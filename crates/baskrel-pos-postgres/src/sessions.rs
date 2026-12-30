//! Register devices, open/close sessions, operator shifts, cash movements, and
//! immutable post-close variances.

use crate::authority::PosPermit;
use crate::{
    Error, Tx, currency_str, is_unique_violation, parse_currency_bytes, positive_i64,
    require_read_committed, validate_request_key, validate_tender_code,
};
use baskrel_pos::authority::{
    OperatorShift, PosCommandEffect, PosPermission, verify_authorized_actor,
};
use baskrel_pos::session::{
    CashMovement, CashMovementKind, PostCloseVariance, RegisterConfig, RegisterSession,
    SessionCloseSummary,
};
use serde_json::json;

/// Reserved `request_key` prefix used exclusively for automatic refund post-close variances.
pub(crate) const AUTO_VARIANCE_KEY_PREFIX: &str = "pos-auto-var:";

/// Input for opening a register session idempotently.
#[derive(Clone, Debug)]
pub struct OpenSessionRequest<'a> {
    pub session_id: u64,
    pub config: &'a RegisterConfig,
    pub actor: u64,
    pub at_ms: i64,
    pub local_day: &'a str,
    pub opening_float_minor: Option<i64>,
    pub request_key: &'a str,
}

/// Input for recording a manual cash drawer movement while a session is open.
#[derive(Clone, Debug)]
pub struct CashMovementRequest<'a> {
    pub store: u64,
    pub session_id: u64,
    pub expected_revision: u64,
    pub movement: CashMovement,
    pub request_key: &'a str,
}

/// Input for closing an open register session.
#[derive(Clone, Debug)]
pub struct CloseSessionRequest<'a> {
    pub store: u64,
    pub session_id: u64,
    pub expected_revision: u64,
    pub actor: u64,
    pub at_ms: i64,
    pub closed_local_day: &'a str,
    pub counted_cash_minor: Option<i64>,
    pub closing_note: Option<&'a str>,
}

/// Result of closing a register session, pairing the immutable close summary with
/// the number of still-open partial sales attributed to that session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedSession {
    pub summary: SessionCloseSummary,
    pub open_partial_count: u64,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub(crate) struct SessionRow {
    pub store_id: i64,
    pub session_id: i64,
    pub register_id: i64,
    pub currency: String,
    pub status: String,
    pub revision: i64,
    pub opened_by: i64,
    pub opened_at_ms: i64,
    pub opened_local_day: String,
    pub last_at_ms: i64,
    pub opening_float_minor: Option<i64>,
    pub cash_in_minor: i64,
    pub cash_out_minor: i64,
    pub cash_sales_minor: i64,
    pub cash_refunds_minor: i64,
    pub closed_by: Option<i64>,
    pub closed_at_ms: Option<i64>,
    pub closed_local_day: Option<String>,
    pub expected_cash_minor: Option<i64>,
    pub counted_cash_minor: Option<i64>,
    pub variance_minor: Option<i64>,
    pub closing_note: Option<String>,
}

pub(crate) async fn lock_session_row(
    tx: &mut Tx<'_>,
    store_id: i64,
    session_id: i64,
) -> Result<SessionRow, Error> {
    require_read_committed(tx).await?;
    let row: Option<SessionRow> = sqlx::query_as(
        "SELECT store_id, session_id, register_id, currency, status, revision,
                opened_by, opened_at_ms, opened_local_day, last_at_ms,
                opening_float_minor, cash_in_minor, cash_out_minor,
                cash_sales_minor, cash_refunds_minor,
                closed_by, closed_at_ms, closed_local_day,
                expected_cash_minor, counted_cash_minor, variance_minor,
                closing_note
         FROM baskrel_pos.sessions
         WHERE store_id = $1 AND session_id = $2
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(session_id)
    .fetch_optional(&mut **tx)
    .await?;
    row.ok_or(Error::NotFound)
}

fn movement_kind_name(kind: CashMovementKind) -> &'static str {
    match kind {
        CashMovementKind::FloatOpen => "float_open",
        CashMovementKind::CashIn => "cash_in",
        CashMovementKind::CashDrop => "cash_drop",
        CashMovementKind::CashOut => "cash_out",
    }
}

fn parse_movement_kind(name: &str) -> Result<CashMovementKind, Error> {
    match name {
        "float_open" => Ok(CashMovementKind::FloatOpen),
        "cash_in" => Ok(CashMovementKind::CashIn),
        "cash_drop" => Ok(CashMovementKind::CashDrop),
        "cash_out" => Ok(CashMovementKind::CashOut),
        _ => Err(Error::Invalid),
    }
}

async fn load_movements(
    tx: &mut Tx<'_>,
    store_id: i64,
    session_id: i64,
) -> Result<Vec<CashMovement>, Error> {
    let rows: Vec<(i64, String, i64, String, i64, i64)> = sqlx::query_as(
        "SELECT movement_id, kind, amount_minor, reason, actor, at_ms
         FROM baskrel_pos.cash_movements
         WHERE store_id = $1 AND session_id = $2
         ORDER BY movement_id",
    )
    .bind(store_id)
    .bind(session_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut movements = Vec::with_capacity(rows.len());
    for (id, kind, amount_minor, reason, actor, at_ms) in rows {
        movements.push(CashMovement {
            id: u64::try_from(id).map_err(|_| Error::Invalid)?,
            kind: parse_movement_kind(&kind)?,
            amount_minor,
            reason,
            actor: u64::try_from(actor).map_err(|_| Error::Invalid)?,
            at_ms,
        });
    }
    Ok(movements)
}

fn hydrate_session(
    row: &SessionRow,
    movements: Vec<CashMovement>,
) -> Result<RegisterSession, Error> {
    let currency = parse_currency_bytes(&row.currency)?;
    let status = match row.status.as_str() {
        "open" => "Open",
        "closed" => "Closed",
        _ => return Err(Error::Invalid),
    };
    let close_summary = if row.status == "closed" {
        Some(SessionCloseSummary {
            session_id: u64::try_from(row.session_id).map_err(|_| Error::Invalid)?,
            store: u64::try_from(row.store_id).map_err(|_| Error::Invalid)?,
            register_id: u64::try_from(row.register_id).map_err(|_| Error::Invalid)?,
            opened_by: u64::try_from(row.opened_by).map_err(|_| Error::Invalid)?,
            opened_at_ms: row.opened_at_ms,
            opened_local_day: row.opened_local_day.clone(),
            closed_by: u64::try_from(row.closed_by.ok_or(Error::Invalid)?)
                .map_err(|_| Error::Invalid)?,
            closed_at_ms: row.closed_at_ms.ok_or(Error::Invalid)?,
            closed_local_day: row.closed_local_day.clone().ok_or(Error::Invalid)?,
            opening_float_minor: row.opening_float_minor,
            cash_in_minor: row.cash_in_minor,
            cash_out_minor: row.cash_out_minor,
            cash_sales_minor: row.cash_sales_minor,
            cash_refunds_minor: row.cash_refunds_minor,
            expected_cash_minor: row.expected_cash_minor,
            counted_cash_minor: row.counted_cash_minor,
            variance_minor: row.variance_minor,
            closing_note: row.closing_note.clone(),
            revision: u64::try_from(row.revision).map_err(|_| Error::Invalid)?,
        })
    } else {
        None
    };
    let value = json!({
        "id": u64::try_from(row.session_id).map_err(|_| Error::Invalid)?,
        "store": u64::try_from(row.store_id).map_err(|_| Error::Invalid)?,
        "register_id": u64::try_from(row.register_id).map_err(|_| Error::Invalid)?,
        "currency": currency,
        "status": status,
        "revision": u64::try_from(row.revision).map_err(|_| Error::Invalid)?,
        "opened_by": u64::try_from(row.opened_by).map_err(|_| Error::Invalid)?,
        "opened_at_ms": row.opened_at_ms,
        "opened_local_day": row.opened_local_day,
        "last_at_ms": row.last_at_ms,
        "opening_float_minor": row.opening_float_minor,
        "cash_in_minor": row.cash_in_minor,
        "cash_out_minor": row.cash_out_minor,
        "cash_sales_minor": row.cash_sales_minor,
        "cash_refunds_minor": row.cash_refunds_minor,
        "movements": movements,
        "close_summary": close_summary,
    });
    serde_json::from_value(value).map_err(|_| Error::Invalid)
}

pub(crate) async fn apply_cash_sale_locked(
    tx: &mut Tx<'_>,
    row: &SessionRow,
    net_cash_collected_minor: i64,
) -> Result<(), Error> {
    if net_cash_collected_minor == 0 {
        return Ok(());
    }
    let mut session = hydrate_session(row, Vec::new())?;
    session.apply_cash_sale(net_cash_collected_minor)?;
    sqlx::query(
        "UPDATE baskrel_pos.sessions
         SET cash_sales_minor = $3, revision = $4
         WHERE store_id = $1 AND session_id = $2",
    )
    .bind(row.store_id)
    .bind(row.session_id)
    .bind(session.cash_sales_minor())
    .bind(i64::try_from(session.revision()).map_err(|_| Error::Invalid)?)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn apply_cash_refund_locked(
    tx: &mut Tx<'_>,
    row: &SessionRow,
    cash_refund_minor: i64,
) -> Result<(), Error> {
    if cash_refund_minor == 0 {
        return Ok(());
    }
    let mut session = hydrate_session(row, Vec::new())?;
    session.apply_cash_refund(cash_refund_minor)?;
    sqlx::query(
        "UPDATE baskrel_pos.sessions
         SET cash_refunds_minor = $3, revision = $4
         WHERE store_id = $1 AND session_id = $2",
    )
    .bind(row.store_id)
    .bind(row.session_id)
    .bind(session.cash_refunds_minor())
    .bind(i64::try_from(session.revision()).map_err(|_| Error::Invalid)?)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn insert_post_close_variance_locked(
    tx: &mut Tx<'_>,
    variance: &PostCloseVariance,
    request_key: &str,
) -> Result<PostCloseVariance, Error> {
    variance.validate()?;
    validate_request_key(request_key, 128)?;
    if let Some(code) = variance.tender_code.as_deref() {
        validate_tender_code(code)?;
    }
    let order_id = variance.order_id.map(positive_i64).transpose()?;
    let tender_code = variance.tender_code.as_deref();
    let store_id = positive_i64(variance.store)?;
    let variance_id = positive_i64(variance.id)?;
    let register_id = positive_i64(variance.register_id)?;
    let session_id = positive_i64(variance.session_id)?;
    let recorded_by = positive_i64(variance.recorded_by)?;

    type ExistingVar = (
        i64,
        i64,
        i64,
        Option<i64>,
        Option<String>,
        i64,
        String,
        i64,
        i64,
    );
    let existing: Option<ExistingVar> = sqlx::query_as(
        "SELECT variance_id, register_id, session_id, order_id, tender_code,
                delta_minor, reason, recorded_by, at_ms
         FROM baskrel_pos.post_close_variances
         WHERE store_id = $1 AND request_key = $2",
    )
    .bind(store_id)
    .bind(request_key)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((eid, ereg, esess, eoid, etc, edelta, ereason, erec, eat)) = existing {
        if (
            eid,
            ereg,
            esess,
            eoid,
            etc.as_deref(),
            edelta,
            ereason.as_str(),
            erec,
            eat,
        ) != (
            variance_id,
            register_id,
            session_id,
            order_id,
            tender_code,
            variance.delta_minor,
            variance.reason.as_str(),
            recorded_by,
            variance.at_ms,
        ) {
            return Err(Error::Conflict);
        }
        return Ok(variance.clone());
    }

    sqlx::query(
        "INSERT INTO baskrel_pos.post_close_variances
         (store_id, variance_id, register_id, session_id, order_id, tender_code,
          delta_minor, reason, recorded_by, at_ms, request_key)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(store_id)
    .bind(variance_id)
    .bind(register_id)
    .bind(session_id)
    .bind(order_id)
    .bind(tender_code)
    .bind(variance.delta_minor)
    .bind(&variance.reason)
    .bind(recorded_by)
    .bind(variance.at_ms)
    .bind(request_key)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Database(err)
        }
    })?;
    Ok(variance.clone())
}

/// Insert automatic post-close refund variances under canonical ascending `variance_id`
/// advisory locks and PK order using the reserved `pos-auto-var:` namespace.
/// Rejects any pre-existing row sharing the `variance_id` or `request_key` instead of
/// reusing standalone variance evidence.
pub(crate) async fn insert_auto_refund_variances_locked(
    tx: &mut Tx<'_>,
    order_id: i64,
    pending: &[(u64, PostCloseVariance)],
) -> Result<(), Error> {
    if pending.is_empty() {
        return Ok(());
    }
    if order_id <= 0 {
        return Err(Error::Invalid);
    }
    let order_id_u64 = u64::try_from(order_id).map_err(|_| Error::Invalid)?;
    let mut sorted: Vec<(u64, &PostCloseVariance)> =
        pending.iter().map(|(pid, v)| (*pid, v)).collect();
    sorted.sort_by_key(|(_, v)| v.id);

    for (_, variance) in &sorted {
        variance.validate()?;
        if variance.order_id != Some(order_id_u64) || variance.tender_code.is_none() {
            return Err(Error::Invalid);
        }
        let lock_key = format!(
            "{AUTO_VARIANCE_KEY_PREFIX}lock:{}:{}",
            variance.store, variance.id
        );
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 736))")
            .bind(lock_key)
            .execute(&mut **tx)
            .await?;
    }

    for (payment_id, variance) in sorted {
        let request_key = format!(
            "{AUTO_VARIANCE_KEY_PREFIX}{}:{order_id}:{payment_id}:{}",
            variance.store, variance.id
        );
        validate_request_key(&request_key, 128)?;
        let store_id = positive_i64(variance.store)?;
        let variance_id = positive_i64(variance.id)?;
        let register_id = positive_i64(variance.register_id)?;
        let session_id = positive_i64(variance.session_id)?;
        let recorded_by = positive_i64(variance.recorded_by)?;
        let inserted = sqlx::query(
            "INSERT INTO baskrel_pos.post_close_variances
             (store_id, variance_id, register_id, session_id, order_id, tender_code,
              delta_minor, reason, recorded_by, at_ms, request_key)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT DO NOTHING",
        )
        .bind(store_id)
        .bind(variance_id)
        .bind(register_id)
        .bind(session_id)
        .bind(order_id)
        .bind(variance.tender_code.as_deref())
        .bind(variance.delta_minor)
        .bind(&variance.reason)
        .bind(recorded_by)
        .bind(variance.at_ms)
        .bind(&request_key)
        .execute(&mut **tx)
        .await?;
        if inserted.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

pub(crate) async fn load_register_location_id(
    tx: &mut Tx<'_>,
    store_id: i64,
    register_id: i64,
) -> Result<i64, Error> {
    let loc: Option<i64> = sqlx::query_scalar(
        "SELECT location_id FROM baskrel_pos.registers
         WHERE store_id = $1 AND register_id = $2 FOR SHARE",
    )
    .bind(store_id)
    .bind(register_id)
    .fetch_optional(&mut **tx)
    .await?;
    loc.ok_or(Error::NotFound)
}

/// Register a physical POS device idempotently for one store.
pub async fn register_device(
    tx: &mut Tx<'_>,
    config: &RegisterConfig,
) -> Result<RegisterConfig, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(config.store)?;
    let register_id = positive_i64(config.register_id)?;
    let currency = currency_str(&config.currency)?;
    if config.location_id <= 0 || config.code.trim().is_empty() || config.label.trim().is_empty() {
        return Err(Error::Invalid);
    }

    let inserted = sqlx::query(
        "INSERT INTO baskrel_pos.registers (store_id, register_id, location_id, code, label, currency)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT DO NOTHING",
    )
    .bind(store_id)
    .bind(register_id)
    .bind(config.location_id)
    .bind(&config.code)
    .bind(&config.label)
    .bind(currency)
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() == 0 {
        let existing: Option<(i64, String, String, String)> = sqlx::query_as(
            "SELECT location_id, code, label, currency FROM baskrel_pos.registers
             WHERE store_id = $1 AND register_id = $2",
        )
        .bind(store_id)
        .bind(register_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((location_id, code, label, cur)) = existing else {
            return Err(Error::Conflict);
        };
        if location_id != config.location_id
            || code != config.code
            || label != config.label
            || cur != currency
        {
            return Err(Error::Conflict);
        }
    }
    Ok(config.clone())
}

/// Open a register session idempotently under `req.request_key`.
pub async fn open_session(
    tx: &mut Tx<'_>,
    req: &OpenSessionRequest<'_>,
) -> Result<RegisterSession, Error> {
    require_read_committed(tx).await?;
    validate_request_key(req.request_key, 128)?;
    let session = RegisterSession::open(
        req.session_id,
        req.config,
        req.actor,
        req.at_ms,
        req.local_day.to_string(),
        req.opening_float_minor,
    )?;
    let store_id = positive_i64(req.config.store)?;
    let register_id = positive_i64(req.config.register_id)?;
    let session_id = positive_i64(req.session_id)?;
    let actor = positive_i64(req.actor)?;
    let currency = currency_str(&req.config.currency)?;

    let existing_by_key: Option<i64> = sqlx::query_scalar(
        "SELECT session_id FROM baskrel_pos.sessions WHERE store_id = $1 AND request_key = $2",
    )
    .bind(store_id)
    .bind(req.request_key)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(existing_id) = existing_by_key {
        let row = lock_session_row(tx, store_id, existing_id).await?;
        if row.session_id != session_id
            || row.register_id != register_id
            || row.currency != currency
            || row.opened_by != actor
            || row.opened_at_ms != req.at_ms
            || row.opened_local_day != req.local_day
            || row.opening_float_minor != req.opening_float_minor
        {
            return Err(Error::Conflict);
        }
        let movements = load_movements(tx, store_id, row.session_id).await?;
        return hydrate_session(&row, movements);
    }

    let reg_currency: Option<String> = sqlx::query_scalar(
        "SELECT currency FROM baskrel_pos.registers
         WHERE store_id = $1 AND register_id = $2 FOR SHARE",
    )
    .bind(store_id)
    .bind(register_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(reg_currency) = reg_currency else {
        return Err(Error::NotFound);
    };
    if reg_currency != currency {
        return Err(Error::Conflict);
    }

    sqlx::query(
        "INSERT INTO baskrel_pos.sessions
         (store_id, session_id, register_id, currency, status, revision,
          opened_by, opened_at_ms, opened_local_day, last_at_ms,
          opening_float_minor, request_key)
         VALUES ($1, $2, $3, $4, 'open', 0, $5, $6, $7, $6, $8, $9)",
    )
    .bind(store_id)
    .bind(session_id)
    .bind(register_id)
    .bind(currency)
    .bind(actor)
    .bind(req.at_ms)
    .bind(req.local_day)
    .bind(req.opening_float_minor)
    .bind(req.request_key)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Database(err)
        }
    })?;
    Ok(session)
}

/// Record the start of an attribution-only operator shift inside a session.
pub async fn record_shift_start(
    tx: &mut Tx<'_>,
    shift_id: u64,
    shift: &OperatorShift,
    request_key: &str,
) -> Result<OperatorShift, Error> {
    require_read_committed(tx).await?;
    validate_request_key(request_key, 128)?;
    let store_id = positive_i64(shift.store)?;
    let shift_id_i64 = positive_i64(shift_id)?;
    let register_id = positive_i64(shift.register_id)?;
    let session_id = positive_i64(shift.session_id)?;
    let person = positive_i64(shift.operator_person)?;
    if shift.started_at_ms < 0
        || shift
            .ended_at_ms
            .is_some_and(|end| end < shift.started_at_ms)
    {
        return Err(Error::Invalid);
    }

    let row = lock_session_row(tx, store_id, session_id).await?;
    if row.register_id != register_id {
        return Err(Error::Conflict);
    }

    // Check replay before lifecycle state so retrying a shift start after shift end
    // or session close returns the recorded shift instead of conflicting on mutable ended_at_ms.
    let existing: Option<(i64, i64, i64, i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT shift_id, register_id, session_id, operator_person, started_at_ms, ended_at_ms
         FROM baskrel_pos.operator_shifts
         WHERE store_id = $1 AND request_key = $2",
    )
    .bind(store_id)
    .bind(request_key)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((esid, ereg, esess, eperson, estart, eend)) = existing {
        if (esid, ereg, esess, eperson, estart)
            != (
                shift_id_i64,
                register_id,
                session_id,
                person,
                shift.started_at_ms,
            )
        {
            return Err(Error::Conflict);
        }
        return Ok(OperatorShift {
            store: shift.store,
            register_id: u64::try_from(ereg).map_err(|_| Error::Invalid)?,
            session_id: u64::try_from(esess).map_err(|_| Error::Invalid)?,
            operator_person: u64::try_from(eperson).map_err(|_| Error::Invalid)?,
            started_at_ms: estart,
            ended_at_ms: eend,
        });
    }

    if row.status != "open" {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }

    sqlx::query(
        "INSERT INTO baskrel_pos.operator_shifts
         (store_id, shift_id, register_id, session_id, operator_person, started_at_ms, ended_at_ms, request_key)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(store_id)
    .bind(shift_id_i64)
    .bind(register_id)
    .bind(session_id)
    .bind(person)
    .bind(shift.started_at_ms)
    .bind(shift.ended_at_ms)
    .bind(request_key)
    .execute(&mut **tx)
    .await
    .map_err(|err| if is_unique_violation(&err) { Error::Conflict } else { Error::Database(err) })?;
    Ok(shift.clone())
}

/// Record the end timestamp of an existing operator shift.
pub async fn record_shift_end(
    tx: &mut Tx<'_>,
    store: u64,
    shift_id: u64,
    ended_at_ms: i64,
) -> Result<OperatorShift, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let shift_id_i64 = positive_i64(shift_id)?;
    let row: Option<(i64, i64, i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT register_id, session_id, operator_person, started_at_ms, ended_at_ms
         FROM baskrel_pos.operator_shifts
         WHERE store_id = $1 AND shift_id = $2
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(shift_id_i64)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((register_id, session_id, operator_person, started_at_ms, existing_end)) = row else {
        return Err(Error::NotFound);
    };
    if ended_at_ms < started_at_ms {
        return Err(Error::Invalid);
    }
    if let Some(prev) = existing_end {
        if prev != ended_at_ms {
            return Err(Error::Conflict);
        }
    } else {
        sqlx::query(
            "UPDATE baskrel_pos.operator_shifts
             SET ended_at_ms = $3
             WHERE store_id = $1 AND shift_id = $2",
        )
        .bind(store_id)
        .bind(shift_id_i64)
        .bind(ended_at_ms)
        .execute(&mut **tx)
        .await?;
    }
    Ok(OperatorShift {
        store,
        register_id: u64::try_from(register_id).map_err(|_| Error::Invalid)?,
        session_id: u64::try_from(session_id).map_err(|_| Error::Invalid)?,
        operator_person: u64::try_from(operator_person).map_err(|_| Error::Invalid)?,
        started_at_ms,
        ended_at_ms: Some(ended_at_ms),
    })
}

/// Record a manual cash drawer movement idempotently on an open session.
pub async fn record_cash_movement(
    tx: &mut Tx<'_>,
    req: &CashMovementRequest<'_>,
) -> Result<RegisterSession, Error> {
    validate_request_key(req.request_key, 128)?;
    let store_id = positive_i64(req.store)?;
    let session_id = positive_i64(req.session_id)?;
    let movement_id = positive_i64(req.movement.id)?;
    let actor = positive_i64(req.movement.actor)?;
    let kind_name = movement_kind_name(req.movement.kind);

    let row = lock_session_row(tx, store_id, session_id).await?;
    let movements = load_movements(tx, store_id, session_id).await?;

    let existing: Option<(i64, i64, String, i64, String, i64, i64)> = sqlx::query_as(
        "SELECT movement_id, session_id, kind, amount_minor, reason, actor, at_ms
         FROM baskrel_pos.cash_movements
         WHERE store_id = $1 AND request_key = $2",
    )
    .bind(store_id)
    .bind(req.request_key)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((emid, esess, ekind, eamt, ereason, eactor, eat)) = existing {
        if (
            emid,
            esess,
            ekind.as_str(),
            eamt,
            ereason.as_str(),
            eactor,
            eat,
        ) != (
            movement_id,
            session_id,
            kind_name,
            req.movement.amount_minor,
            req.movement.reason.as_str(),
            actor,
            req.movement.at_ms,
        ) {
            return Err(Error::Conflict);
        }
        return hydrate_session(&row, movements);
    }

    let mut session = hydrate_session(&row, movements)?;
    session.record_movement(req.expected_revision, req.movement.clone())?;

    sqlx::query(
        "INSERT INTO baskrel_pos.cash_movements
         (store_id, movement_id, session_id, kind, amount_minor, reason, actor, at_ms, request_key)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(store_id)
    .bind(movement_id)
    .bind(session_id)
    .bind(kind_name)
    .bind(req.movement.amount_minor)
    .bind(&req.movement.reason)
    .bind(actor)
    .bind(req.movement.at_ms)
    .bind(req.request_key)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Database(err)
        }
    })?;

    sqlx::query(
        "UPDATE baskrel_pos.sessions
         SET opening_float_minor = $3,
             cash_in_minor = $4,
             cash_out_minor = $5,
             last_at_ms = $6,
             revision = $7
         WHERE store_id = $1 AND session_id = $2",
    )
    .bind(store_id)
    .bind(session_id)
    .bind(session.opening_float_minor())
    .bind(session.cash_in_minor())
    .bind(session.cash_out_minor())
    .bind(session.last_at_ms())
    .bind(i64::try_from(session.revision()).map_err(|_| Error::Invalid)?)
    .execute(&mut **tx)
    .await?;

    Ok(session)
}

/// Load a register session and its ordered manual cash movements under `READ COMMITTED`.
pub async fn load_session(
    tx: &mut Tx<'_>,
    store: u64,
    session_id: u64,
) -> Result<RegisterSession, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let session_id_i64 = positive_i64(session_id)?;
    let row: Option<SessionRow> = sqlx::query_as(
        "SELECT store_id, session_id, register_id, currency, status, revision,
                opened_by, opened_at_ms, opened_local_day, last_at_ms,
                opening_float_minor, cash_in_minor, cash_out_minor,
                cash_sales_minor, cash_refunds_minor,
                closed_by, closed_at_ms, closed_local_day,
                expected_cash_minor, counted_cash_minor, variance_minor,
                closing_note
         FROM baskrel_pos.sessions
         WHERE store_id = $1 AND session_id = $2",
    )
    .bind(store_id)
    .bind(session_id_i64)
    .fetch_optional(&mut **tx)
    .await?;
    let row = row.ok_or(Error::NotFound)?;
    let movements = load_movements(tx, store_id, session_id_i64).await?;
    hydrate_session(&row, movements)
}

/// Close an open register session and capture the count of still-open partial sales.
pub async fn close_session(
    tx: &mut Tx<'_>,
    req: &CloseSessionRequest<'_>,
) -> Result<ClosedSession, Error> {
    let store_id = positive_i64(req.store)?;
    let session_id = positive_i64(req.session_id)?;
    let closed_by = positive_i64(req.actor)?;
    let row = lock_session_row(tx, store_id, session_id).await?;
    let movements = load_movements(tx, store_id, session_id).await?;
    let mut session = hydrate_session(&row, movements)?;

    let summary = session.close(
        req.expected_revision,
        req.actor,
        req.at_ms,
        req.closed_local_day.to_string(),
        req.counted_cash_minor,
        req.closing_note.map(ToOwned::to_owned),
    )?;
    let open_partial_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_pos.sales
         WHERE store_id = $1 AND opened_session_id = $2 AND state = 'open_partial'",
    )
    .bind(store_id)
    .bind(session_id)
    .fetch_one(&mut **tx)
    .await?;

    sqlx::query(
        "UPDATE baskrel_pos.sessions
         SET status = 'closed',
             revision = $3,
             last_at_ms = $4,
             closed_by = $5,
             closed_at_ms = $6,
             closed_local_day = $7,
             expected_cash_minor = $8,
             counted_cash_minor = $9,
             variance_minor = $10,
             closing_note = $11,
             open_partial_count = $12
         WHERE store_id = $1 AND session_id = $2",
    )
    .bind(store_id)
    .bind(session_id)
    .bind(i64::try_from(summary.revision).map_err(|_| Error::Invalid)?)
    .bind(summary.closed_at_ms)
    .bind(closed_by)
    .bind(summary.closed_at_ms)
    .bind(&summary.closed_local_day)
    .bind(summary.expected_cash_minor)
    .bind(summary.counted_cash_minor)
    .bind(summary.variance_minor)
    .bind(&summary.closing_note)
    .bind(open_partial_count)
    .execute(&mut **tx)
    .await?;

    Ok(ClosedSession {
        summary,
        open_partial_count: u64::try_from(open_partial_count).map_err(|_| Error::Invalid)?,
    })
}

/// Append an immutable post-close variance row against an already-closed session
/// after consuming a fresh confirmed `RecordPostCloseVariance` permit whose terms
/// match the variance exactly.
pub async fn record_post_close_variance<P: PosPermit>(
    tx: &mut Tx<'_>,
    variance: &PostCloseVariance,
    currency: [u8; 3],
    order_id: Option<u64>,
    tender_code: Option<&str>,
    request_key: &str,
    permit: P,
) -> Result<PostCloseVariance, Error> {
    variance.validate()?;
    if request_key.starts_with(AUTO_VARIANCE_KEY_PREFIX) {
        return Err(Error::Invalid);
    }
    if variance.order_id != order_id || variance.tender_code.as_deref() != tender_code {
        return Err(Error::Invalid);
    }
    let (permit_actor, cmd) = permit.into_pos_parts();
    verify_authorized_actor(permit_actor, &cmd)?;
    let expected_effect = PosCommandEffect::PostCloseVariance {
        order_id,
        tender_code: tender_code.map(ToOwned::to_owned),
        delta_minor: variance.delta_minor,
        currency,
    };
    if permit_actor.person != variance.recorded_by
        || cmd.permission != PosPermission::RecordPostCloseVariance
        || cmd.store != variance.store
        || cmd.register_id != variance.register_id
        || cmd.session_id != variance.session_id
        || cmd.order_id != order_id
        || cmd.amount_minor != Some(variance.delta_minor)
        || cmd.effect.as_ref() != Some(&expected_effect)
    {
        return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
    }
    let currency_code = currency_str(&currency)?;
    if let Some(code) = tender_code {
        validate_tender_code(code)?;
    }
    let store_id = positive_i64(variance.store)?;
    let register_id = positive_i64(variance.register_id)?;
    let session_id = positive_i64(variance.session_id)?;
    let row = lock_session_row(tx, store_id, session_id).await?;
    if row.register_id != register_id || row.currency != currency_code {
        return Err(Error::Conflict);
    }
    if cmd.expected_revision != u64::try_from(row.revision).map_err(|_| Error::Invalid)? {
        return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
    }
    if row.status != "closed" {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }
    insert_post_close_variance_locked(tx, variance, request_key).await
}
