//! Register session lifecycle, drawer movements, overdue detection, and close variance math.

use crate::Error;
use baskrel_values::ArithmeticError;
use serde::{Deserialize, Serialize};

/// Static identity, stock location, and currency configuration for a physical POS register.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterConfig {
    pub store: u64,
    pub register_id: u64,
    pub location_id: i64,
    pub code: String,
    pub label: String,
    pub currency: [u8; 3],
}

impl RegisterConfig {
    fn validate(&self) -> Result<(), Error> {
        if self.store == 0
            || self.register_id == 0
            || self.location_id <= 0
            || self.code.trim().is_empty()
            || self.label.trim().is_empty()
            || !self.currency.iter().all(u8::is_ascii_uppercase)
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// Lifecycle state of a register session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionStatus {
    Open,
    Closed,
}

/// Classification for manual drawer cash movements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CashMovementKind {
    FloatOpen,
    CashIn,
    CashDrop,
    CashOut,
}

/// Audited cash movement affecting the drawer outside of sales and refunds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashMovement {
    pub id: u64,
    pub kind: CashMovementKind,
    pub amount_minor: i64,
    pub reason: String,
    pub actor: u64,
    pub at_ms: i64,
}

/// Immutable summary produced when a register session is closed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCloseSummary {
    pub session_id: u64,
    pub store: u64,
    pub register_id: u64,
    pub opened_by: u64,
    pub opened_at_ms: i64,
    pub opened_local_day: String,
    pub closed_by: u64,
    pub closed_at_ms: i64,
    pub closed_local_day: String,
    pub opening_float_minor: Option<i64>,
    pub cash_in_minor: i64,
    pub cash_out_minor: i64,
    pub cash_sales_minor: i64,
    pub cash_refunds_minor: i64,
    pub expected_cash_minor: Option<i64>,
    pub counted_cash_minor: Option<i64>,
    pub variance_minor: Option<i64>,
    pub closing_note: Option<String>,
    pub revision: u64,
}

/// Append-only adjustment recorded against an already-closed register session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostCloseVariance {
    pub id: u64,
    pub store: u64,
    pub register_id: u64,
    pub session_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tender_code: Option<String>,
    pub delta_minor: i64,
    pub reason: String,
    pub recorded_by: u64,
    pub at_ms: i64,
}

impl PostCloseVariance {
    /// Validate required identifiers, attribution, delta, timestamp, and reason.
    /// A zero delta is permitted only when attributed to both an order and a tender code
    /// (e.g. a post-close rounded-to-zero cash credit).
    pub fn validate(&self) -> Result<(), Error> {
        if self.id == 0
            || self.store == 0
            || self.register_id == 0
            || self.session_id == 0
            || self.recorded_by == 0
            || self.at_ms < 0
            || self.reason.trim().is_empty()
            || self.order_id == Some(0)
        {
            return Err(Error::Invalid);
        }
        if let Some(code) = self.tender_code.as_deref() {
            crate::tender::validate_tender_code(code).map_err(|_| Error::Invalid)?;
        }
        if self.delta_minor == 0 && (self.order_id.is_none() || self.tender_code.is_none()) {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// In-memory aggregate tracking a register session's expected cash and revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterSession {
    id: u64,
    store: u64,
    register_id: u64,
    currency: [u8; 3],
    status: SessionStatus,
    revision: u64,
    opened_by: u64,
    opened_at_ms: i64,
    opened_local_day: String,
    last_at_ms: i64,
    opening_float_minor: Option<i64>,
    cash_in_minor: i64,
    cash_out_minor: i64,
    cash_sales_minor: i64,
    cash_refunds_minor: i64,
    movements: Vec<CashMovement>,
    close_summary: Option<SessionCloseSummary>,
}

fn checked_expected(
    opening_float_minor: Option<i64>,
    cash_in_minor: i64,
    cash_out_minor: i64,
    cash_sales_minor: i64,
    cash_refunds_minor: i64,
) -> Result<Option<i64>, Error> {
    let Some(float) = opening_float_minor else {
        return Ok(None);
    };
    let expected = float
        .checked_add(cash_in_minor)
        .and_then(|v| v.checked_sub(cash_out_minor))
        .and_then(|v| v.checked_add(cash_sales_minor))
        .and_then(|v| v.checked_sub(cash_refunds_minor))
        .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;
    Ok(Some(expected))
}

impl RegisterSession {
    /// Open a new register session with an optional opening float count.
    pub fn open(
        id: u64,
        config: &RegisterConfig,
        actor: u64,
        at_ms: i64,
        local_day: String,
        opening_float_minor: Option<i64>,
    ) -> Result<Self, Error> {
        config.validate()?;
        if id == 0
            || actor == 0
            || at_ms < 0
            || local_day.trim().is_empty()
            || opening_float_minor.is_some_and(|v| v < 0)
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            id,
            store: config.store,
            register_id: config.register_id,
            currency: config.currency,
            status: SessionStatus::Open,
            revision: 0,
            opened_by: actor,
            opened_at_ms: at_ms,
            opened_local_day: local_day,
            last_at_ms: at_ms,
            opening_float_minor,
            cash_in_minor: 0,
            cash_out_minor: 0,
            cash_sales_minor: 0,
            cash_refunds_minor: 0,
            movements: Vec::new(),
            close_summary: None,
        })
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn store(&self) -> u64 {
        self.store
    }

    pub fn register_id(&self) -> u64 {
        self.register_id
    }

    pub fn currency(&self) -> [u8; 3] {
        self.currency
    }

    pub fn status(&self) -> SessionStatus {
        self.status
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn opened_by(&self) -> u64 {
        self.opened_by
    }

    pub fn opened_at_ms(&self) -> i64 {
        self.opened_at_ms
    }

    pub fn opened_local_day(&self) -> &str {
        &self.opened_local_day
    }

    pub fn last_at_ms(&self) -> i64 {
        self.last_at_ms
    }

    pub fn opening_float_minor(&self) -> Option<i64> {
        self.opening_float_minor
    }

    pub fn cash_in_minor(&self) -> i64 {
        self.cash_in_minor
    }

    pub fn cash_out_minor(&self) -> i64 {
        self.cash_out_minor
    }

    pub fn cash_sales_minor(&self) -> i64 {
        self.cash_sales_minor
    }

    pub fn cash_refunds_minor(&self) -> i64 {
        self.cash_refunds_minor
    }

    pub fn expected_cash_minor(&self) -> Option<i64> {
        checked_expected(
            self.opening_float_minor,
            self.cash_in_minor,
            self.cash_out_minor,
            self.cash_sales_minor,
            self.cash_refunds_minor,
        )
        .ok()
        .flatten()
    }

    pub fn movements(&self) -> &[CashMovement] {
        &self.movements
    }

    pub fn close_summary(&self) -> Option<&SessionCloseSummary> {
        self.close_summary.as_ref()
    }

    /// Record a manual cash drawer movement while the session is open.
    pub fn record_movement(
        &mut self,
        expected_revision: u64,
        movement: CashMovement,
    ) -> Result<(), Error> {
        if self.status != SessionStatus::Open {
            return Err(Error::InvalidState);
        }
        if expected_revision != self.revision {
            return Err(Error::Stale);
        }
        if movement.id == 0
            || movement.actor == 0
            || movement.amount_minor <= 0
            || movement.at_ms < self.last_at_ms
            || movement.reason.trim().is_empty()
            || self
                .movements
                .iter()
                .any(|existing| existing.id == movement.id)
        {
            return Err(Error::Invalid);
        }

        let mut next_float = self.opening_float_minor;
        let mut next_in = self.cash_in_minor;
        let mut next_out = self.cash_out_minor;
        match movement.kind {
            CashMovementKind::FloatOpen => {
                if next_float.is_some() {
                    return Err(Error::InvalidState);
                }
                next_float = Some(movement.amount_minor);
            }
            CashMovementKind::CashIn => {
                next_in = next_in
                    .checked_add(movement.amount_minor)
                    .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;
            }
            CashMovementKind::CashDrop | CashMovementKind::CashOut => {
                next_out = next_out
                    .checked_add(movement.amount_minor)
                    .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;
            }
        }
        checked_expected(
            next_float,
            next_in,
            next_out,
            self.cash_sales_minor,
            self.cash_refunds_minor,
        )?;
        let next_revision = self
            .revision
            .checked_add(1)
            .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;

        self.opening_float_minor = next_float;
        self.cash_in_minor = next_in;
        self.cash_out_minor = next_out;
        self.last_at_ms = movement.at_ms;
        self.revision = next_revision;
        self.movements.push(movement);
        Ok(())
    }

    /// Add net cash collected from a sale (tendered minus change, already including cash rounding).
    pub fn apply_cash_sale(&mut self, net_cash_collected_minor: i64) -> Result<(), Error> {
        if self.status != SessionStatus::Open {
            return Err(Error::InvalidState);
        }
        if net_cash_collected_minor < 0 {
            return Err(Error::Invalid);
        }
        let next_sales = self
            .cash_sales_minor
            .checked_add(net_cash_collected_minor)
            .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;
        checked_expected(
            self.opening_float_minor,
            self.cash_in_minor,
            self.cash_out_minor,
            next_sales,
            self.cash_refunds_minor,
        )?;
        let next_revision = self
            .revision
            .checked_add(1)
            .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;

        self.cash_sales_minor = next_sales;
        self.revision = next_revision;
        Ok(())
    }

    /// Subtract cash refunded from the open drawer balance.
    pub fn apply_cash_refund(&mut self, cash_refund_minor: i64) -> Result<(), Error> {
        if self.status != SessionStatus::Open {
            return Err(Error::InvalidState);
        }
        if cash_refund_minor < 0 {
            return Err(Error::Invalid);
        }
        let next_refunds = self
            .cash_refunds_minor
            .checked_add(cash_refund_minor)
            .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;
        checked_expected(
            self.opening_float_minor,
            self.cash_in_minor,
            self.cash_out_minor,
            self.cash_sales_minor,
            next_refunds,
        )?;
        let next_revision = self
            .revision
            .checked_add(1)
            .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;

        self.cash_refunds_minor = next_refunds;
        self.revision = next_revision;
        Ok(())
    }

    /// Flag sessions whose local calendar day rolled over or elapsed time reached the threshold.
    pub fn is_overdue(&self, current_local_day: &str, now_ms: i64, overdue_after_ms: i64) -> bool {
        self.status == SessionStatus::Open
            && (current_local_day != self.opened_local_day
                || now_ms.saturating_sub(self.opened_at_ms) >= overdue_after_ms)
    }

    /// Close the session and compute signed variance (`counted - expected`) when both are present.
    pub fn close(
        &mut self,
        expected_revision: u64,
        actor: u64,
        at_ms: i64,
        closed_local_day: String,
        counted_cash_minor: Option<i64>,
        closing_note: Option<String>,
    ) -> Result<SessionCloseSummary, Error> {
        if self.status != SessionStatus::Open {
            return Err(Error::InvalidState);
        }
        if expected_revision != self.revision {
            return Err(Error::Stale);
        }
        if actor == 0
            || at_ms < self.last_at_ms
            || closed_local_day.trim().is_empty()
            || counted_cash_minor.is_some_and(|v| v < 0)
            || (counted_cash_minor.is_some() && self.opening_float_minor.is_none())
        {
            return Err(Error::Invalid);
        }
        let expected_cash_minor = checked_expected(
            self.opening_float_minor,
            self.cash_in_minor,
            self.cash_out_minor,
            self.cash_sales_minor,
            self.cash_refunds_minor,
        )?;
        let variance_minor = match (counted_cash_minor, expected_cash_minor) {
            (Some(counted), Some(expected)) => Some(
                counted
                    .checked_sub(expected)
                    .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?,
            ),
            _ => None,
        };
        let next_revision = self
            .revision
            .checked_add(1)
            .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;

        let summary = SessionCloseSummary {
            session_id: self.id,
            store: self.store,
            register_id: self.register_id,
            opened_by: self.opened_by,
            opened_at_ms: self.opened_at_ms,
            opened_local_day: self.opened_local_day.clone(),
            closed_by: actor,
            closed_at_ms: at_ms,
            closed_local_day,
            opening_float_minor: self.opening_float_minor,
            cash_in_minor: self.cash_in_minor,
            cash_out_minor: self.cash_out_minor,
            cash_sales_minor: self.cash_sales_minor,
            cash_refunds_minor: self.cash_refunds_minor,
            expected_cash_minor,
            counted_cash_minor,
            variance_minor,
            closing_note,
            revision: next_revision,
        };
        self.status = SessionStatus::Closed;
        self.last_at_ms = at_ms;
        self.revision = next_revision;
        self.close_summary = Some(summary.clone());
        Ok(summary)
    }
}
