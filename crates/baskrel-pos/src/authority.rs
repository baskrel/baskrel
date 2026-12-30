//! Store-scoped POS permissions, commands, and attribution-only operator shifts.

use crate::Error;
use crate::basket::DiscountTarget;
use baskrel_access::{Actor, Operation, Permission, Protection};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Fine-grained POS staff permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PosPermission {
    OpenSession,
    CloseSession,
    ParkBasket,
    LookupItem,
    Checkout,
    ApplyCashierCoupon,
    RecordCashMovement,
    ManualDiscountOverride,
    TenderReclassify,
    ProcessReturn,
    RecordPostCloseVariance,
}

impl Permission for PosPermission {
    fn protection(self) -> Protection {
        match self {
            Self::ManualDiscountOverride
            | Self::TenderReclassify
            | Self::ProcessReturn
            | Self::RecordPostCloseVariance => Protection::Confirm,
            Self::OpenSession
            | Self::CloseSession
            | Self::ParkBasket
            | Self::LookupItem
            | Self::Checkout
            | Self::ApplyCashierCoupon
            | Self::RecordCashMovement => Protection::Routine,
        }
    }
}

/// Physical disposition kind bound inside a confirmed return command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PosReturnDisposition {
    Restock,
    Discard,
    Quarantine,
}

/// Operation-specific material effect terms bound into [`PosCommand`] equality
/// so confirmation proofs cannot be replayed against altered targets or terms.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PosCommandEffect {
    ManualOverride {
        target: DiscountTarget,
        amount_minor: i64,
        currency: [u8; 3],
    },
    Return {
        line_id: u64,
        quantity_thousandths: i64,
        disposition: PosReturnDisposition,
        currency: [u8; 3],
        post_close: bool,
        variance_reason: Option<String>,
        /// Ordered refund allocations `(capture_payment_id, tender_code, applied_minor, physical_cash_minor)`.
        refunds: Vec<(u64, String, i64, i64)>,
    },
    AbortPaid {
        order_id: u64,
        session_id: u64,
        currency: [u8; 3],
        post_close: bool,
        variance_reason: Option<String>,
        /// Ordered refund allocations `(capture_payment_id, tender_code, applied_minor, physical_cash_minor)`.
        refunds: Vec<(u64, String, i64, i64)>,
    },
    Reclassify {
        original_payment_id: u64,
        from_tender_code: String,
        to_tender_code: String,
        amount_minor: i64,
        currency: [u8; 3],
        post_close: bool,
    },
    PostCloseVariance {
        order_id: Option<u64>,
        tender_code: Option<String>,
        delta_minor: i64,
        currency: [u8; 3],
    },
}

/// Effect-bearing POS command bound to exact target, revision, amount, and operation
/// terms for confirmation checks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PosCommand {
    pub permission: PosPermission,
    pub store: u64,
    pub register_id: u64,
    pub session_id: u64,
    pub expected_revision: u64,
    pub order_id: Option<u64>,
    pub amount_minor: Option<i64>,
    pub effect: Option<PosCommandEffect>,
}

impl PosCommand {
    pub fn store(&self) -> u64 {
        self.store
    }
}

impl Operation for PosCommand {
    type Permission = PosPermission;

    fn permission(&self) -> Self::Permission {
        self.permission
    }

    fn target(&self) -> u64 {
        if let Some(order_id) = self.order_id {
            order_id
        } else if self.session_id != 0 {
            self.session_id
        } else {
            self.register_id
        }
    }

    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Self::Permission>) -> bool {
        self.store != 0
            && actor.person != 0
            && actor.store == self.store
            && grants.contains(&self.permission)
    }
}

/// Attribution record for who worked at a register during a session.
/// Never carries or caches continuing `baskrel_access::Session` authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorShift {
    pub store: u64,
    pub register_id: u64,
    pub session_id: u64,
    pub operator_person: u64,
    pub started_at_ms: i64,
    pub ended_at_ms: Option<i64>,
}

/// Verify that an authenticated actor matches the command's store scope.
///
/// Callers MUST pass the [`Actor`] extracted directly from
/// `baskrel_access::Authorized::into_parts()` (never an unverified caller-supplied
/// actor ID). This helper checks store-scope alignment and non-zero identifiers
/// only; it does not verify live grants or confirmation state on its own.
pub fn verify_authorized_actor(actor: Actor, command: &PosCommand) -> Result<(), Error> {
    if actor.store == 0
        || actor.person == 0
        || command.store() == 0
        || actor.store != command.store()
    {
        return Err(Error::Unauthorized);
    }
    Ok(())
}
