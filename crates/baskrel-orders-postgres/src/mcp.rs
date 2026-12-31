//! Opt-in staff order tools. Supply the active actor and assignments under the authority lock.
use crate::{Error, OrderSummary, Tx, get_order_summary};
use baskrel_access::{Actor, Effect, Kind, Operation, Permission, Protection, Tier};
use baskrel_mcp::{Error as ToolError, Registry, Tool};
use std::collections::BTreeSet;

#[cfg(all(feature = "inventory", feature = "payments"))]
pub mod cancellation;
pub mod create;
pub mod edits;
pub mod fulfilment;
#[cfg(feature = "payments")]
pub mod payments;
pub mod read;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize)]
pub enum OrderPermission {
    ListOrders,
    ReadOrder,
    ReadTotals,
    ReadBalance,
    ReadCustomer,
    ReadShippingAddress,
    ReadBillingAddress,
    ReadCustomerNotes,
    ReadInternalNotes,
    ReadPaymentHistory,
    CreateOrder,
    AddCustomerNote,
    AddInternalNote,
    EditOrder,
    CreditCharge,
    CancelUnpaid,
    CancelCommitted,
    AdvanceFulfilment,
    Transition(u32),
    CompleteOrder,
    ReturnOrder,
    RecordManualPayment,
    AuthorizePayment,
    CapturePayment,
    VoidPayment,
    Refund,
    RecoverPayment,
}

impl OrderPermission {
    /// Map the trusted store's action code to its policy classification.
    pub const fn effect(self, code: u32) -> Effect {
        Effect {
            code,
            kind: self.kind(),
        }
    }
    const fn kind(self) -> Kind {
        use OrderPermission::*;
        match self {
            ListOrders | ReadOrder | ReadTotals | ReadBalance | ReadCustomer
            | ReadShippingAddress | ReadBillingAddress | ReadCustomerNotes | ReadInternalNotes
            | ReadPaymentHistory | CreateOrder | AddCustomerNote | AddInternalNote | EditOrder
            | CreditCharge | CancelUnpaid | AdvanceFulfilment | Transition(_) | CompleteOrder
            | ReturnOrder => Kind::Configurable,
            CancelCommitted => Kind::CancelCommitted,
            RecordManualPayment | CapturePayment | Refund => Kind::Money,
            AuthorizePayment | VoidPayment | RecoverPayment => Kind::Attempt,
        }
    }
}

impl Permission for OrderPermission {
    fn protection(self) -> Protection {
        match self.kind().default_tier() {
            Tier::Passkey | Tier::Ask => Protection::Confirm,
            Tier::Routine => Protection::Routine,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OrderCommand {
    Read(read::ReadCommand),
    Create(create::CreateCommand),
    Edit(edits::EditCommand),
    Fulfilment(fulfilment::FulfilmentCommand),
    #[cfg(feature = "payments")]
    Payment(payments::PaymentCommand),
    #[cfg(all(feature = "inventory", feature = "payments"))]
    Cancel(cancellation::CancelCommand),
}

impl Operation for OrderCommand {
    type Permission = OrderPermission;

    fn permission(&self) -> OrderPermission {
        match self {
            Self::Read(c) => c.permission(),
            Self::Create(c) => c.permission(),
            Self::Edit(c) => c.permission(),
            Self::Fulfilment(c) => c.permission(),
            #[cfg(feature = "payments")]
            Self::Payment(c) => c.permission(),
            #[cfg(all(feature = "inventory", feature = "payments"))]
            Self::Cancel(c) => c.permission(),
        }
    }

    fn target(&self) -> u64 {
        match self {
            Self::Read(c) => c.target(),
            Self::Create(c) => c.target(),
            Self::Edit(c) => c.target(),
            Self::Fulfilment(c) => c.target(),
            #[cfg(feature = "payments")]
            Self::Payment(c) => c.target(),
            #[cfg(all(feature = "inventory", feature = "payments"))]
            Self::Cancel(c) => c.target(),
        }
    }

    fn in_scope(&self, actor: Actor, grants: &BTreeSet<OrderPermission>) -> bool {
        match self {
            Self::Read(c) => c.in_scope(actor, grants),
            Self::Create(c) => c.in_scope(actor, grants),
            Self::Edit(c) => c.in_scope(actor, grants),
            Self::Fulfilment(c) => c.in_scope(actor, grants),
            #[cfg(feature = "payments")]
            Self::Payment(c) => c.in_scope(actor, grants),
            #[cfg(all(feature = "inventory", feature = "payments"))]
            Self::Cancel(c) => c.in_scope(actor, grants),
        }
    }
}

pub enum OrderSnapshot {
    Read(Box<read::ReadSnapshot>),
    Create(Box<create::CreateSnapshot>),
    Edit(Box<edits::EditSnapshot>),
    Fulfilment(Box<fulfilment::FulfilmentSnapshot>),
    #[cfg(feature = "payments")]
    Payment(Box<payments::PaymentSnapshot>),
    #[cfg(all(feature = "inventory", feature = "payments"))]
    Cancel(Box<cancellation::CancelSnapshot>),
}

/// The host intersects assignments and locations for this actor before each load.
#[derive(Clone, Copy)]
pub struct OrderScope<'a> {
    pub actor: Actor,
    pub allowed_ids: &'a [i64],
}

impl OrderScope<'_> {
    /// Register sales require the POS path, even on a shared sales channel.
    pub async fn lock_ordinary(&self, tx: &mut Tx<'_>, id: i64) -> Result<OrderSummary, Error> {
        let order = self.lock(tx, id).await?;
        if sqlx::query_scalar::<_, bool>("SELECT to_regnamespace('baskrel_pos') IS NOT NULL")
            .fetch_one(&mut **tx)
            .await?
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM baskrel_pos.sales WHERE store_id=$1 AND order_id=$2)",
            )
            .bind(order.store_id as i64)
            .bind(id)
            .fetch_one(&mut **tx)
            .await?
        {
            return Err(Error::Unauthorized);
        }
        Ok(order)
    }

    /// Lock only a permitted parent, then take a fresh snapshot after any wait.
    pub async fn lock(&self, tx: &mut Tx<'_>, id: i64) -> Result<OrderSummary, Error> {
        if !self.allowed_ids.contains(&id) {
            return Err(Error::Unauthorized);
        }
        let store = crate::summary::validate_positive_u64(self.actor.store)?;
        sqlx::query(
            "SELECT 1 FROM baskrel_orders.orders WHERE store_id=$1 AND order_id=$2 FOR UPDATE",
        )
        .bind(store)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Unauthorized)?;
        get_order_summary(tx, self.actor.store, id)
            .await?
            .ok_or(Error::Unauthorized)
    }
}

pub fn tools() -> Vec<Tool<OrderCommand, OrderSnapshot>> {
    let mut tools = read::tools();
    tools.extend(create::tools());
    tools.extend(edits::tools());
    tools.extend(fulfilment::tools());
    #[cfg(feature = "payments")]
    tools.extend(payments::tools());
    #[cfg(all(feature = "inventory", feature = "payments"))]
    tools.extend(cancellation::tools());
    tools
}

/// Also apply these requirements with Registry::require in a composed registry.
pub fn prerequisites(permission: OrderPermission) -> &'static [OrderPermission] {
    use OrderPermission::*;
    match permission {
        ReadBalance | ReadCustomerNotes | ReadInternalNotes | ReadPaymentHistory
        | AddCustomerNote | AddInternalNote | AdvanceFulfilment => &[ReadOrder],
        CompleteOrder => &[ReadOrder, ReadBalance],
        RecordManualPayment | AuthorizePayment | CapturePayment | VoidPayment | Refund
        | RecoverPayment => &[ReadOrder, ReadBalance, ReadPaymentHistory],
        EditOrder | CreditCharge | CancelUnpaid | CancelCommitted | ReturnOrder => {
            &[ReadOrder, ReadTotals, ReadBalance]
        }
        _ => &[],
    }
}

pub fn registry() -> Result<Registry<OrderCommand, OrderSnapshot>, ToolError> {
    let definitions = tools();
    let mut registry = Registry::new(definitions)?;
    for tool in tools() {
        registry.require(tool.name, prerequisites(tool.permission).iter().copied())?;
    }
    Ok(registry)
}
