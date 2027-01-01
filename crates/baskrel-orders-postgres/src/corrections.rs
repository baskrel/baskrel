use crate::{Error, Tx, summary::validate_positive_u64};
use baskrel_access::{Actor, Authorized, Operation, Permission, Protection};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BuyerPermission {
    Correct,
}

impl Permission for BuyerPermission {
    fn protection(self) -> Protection {
        Protection::Confirm
    }
}

/// Closed codes keep customer details out of retained staff evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorrectionReason {
    WrongCustomer,
    WrongContext,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct BuyerCorrection {
    pub store_id: u64,
    pub order_id: i64,
    pub expected_revision: i64,
    pub command_id: i64,
    pub customer_id: u64,
    /// Trusted (company, membership) for this customer, or None for personal.
    pub company: Option<(u64, u64)>,
    pub reason: CorrectionReason,
}

impl Operation for BuyerCorrection {
    type Permission = BuyerPermission;
    fn permission(&self) -> BuyerPermission {
        BuyerPermission::Correct
    }
    fn target(&self) -> u64 {
        self.order_id.try_into().unwrap_or_default()
    }
    fn in_scope(&self, actor: Actor, _: &BTreeSet<BuyerPermission>) -> bool {
        actor.store == self.store_id
            && self.order_id > 0
            && self.command_id > 0
            && (0..i64::MAX).contains(&self.expected_revision)
            && validate_positive_u64(self.customer_id).is_ok()
            && self.company.is_none_or(|(c, m)| {
                validate_positive_u64(c).is_ok() && validate_positive_u64(m).is_ok()
            })
    }
}

/// Consume fresh confirmation under the staff lock. The host must verify
/// the target customer and any membership before confirmation and execution.
/// Returns false for an exact replay while the destination assignment is
/// retained. Once erased, the same command returns [`Error::Conflict`].
/// Propagate errors to roll back.
pub async fn correct_buyer(
    tx: &mut Tx<'_>,
    permit: Authorized<BuyerCorrection>,
    now_ms: i64,
) -> Result<bool, Error> {
    let (actor, c) = permit.into_parts();
    let staff = validate_positive_u64(actor.person)?;
    let customer = validate_positive_u64(c.customer_id)?;
    let (company, membership) = c.company.unzip();
    let company = company.map(validate_positive_u64).transpose()?;
    let membership = membership.map(validate_positive_u64).transpose()?;
    let reason = match c.reason {
        CorrectionReason::WrongCustomer => "customer",
        CorrectionReason::WrongContext => "context",
    };
    if now_ms < 0 {
        return Err(Error::Invalid);
    }
    if !baskrel_customer_accounts_postgres::customer_exists(tx, actor.store, c.customer_id)
        .await
        .map_err(crate::buyers::account_error)?
    {
        return Err(Error::Unauthorized);
    }
    sqlx::query_scalar::<_, i64>(
        "SELECT order_id FROM baskrel_orders.orders
        WHERE order_id=$1 AND store_id=$2
        FOR UPDATE",
    )
    .bind(c.order_id)
    .bind(validate_positive_u64(actor.store)?)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Unauthorized)?;

    let replay: Option<bool> = sqlx::query_scalar(
        "SELECT h.actor=$3 AND h.revision=$4 AND h.reason=$5
         AND a.customer_id IS NOT DISTINCT FROM $6 AND a.company_id IS NOT DISTINCT FROM $7
         AND a.membership_id IS NOT DISTINCT FROM $8
         FROM baskrel_orders.buyer_corrections h JOIN baskrel_orders.buyer_assignments a
           ON a.order_id=h.order_id AND a.revision=h.revision+1
         WHERE h.order_id=$1 AND h.command_id=$2",
    )
    .bind(c.order_id)
    .bind(c.command_id)
    .bind(staff)
    .bind(c.expected_revision)
    .bind(reason)
    .bind(customer)
    .bind(company)
    .bind(membership)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(matches) = replay {
        return if matches {
            Ok(false)
        } else {
            Err(Error::Conflict)
        };
    }
    let saved = sqlx::query("INSERT INTO baskrel_orders.buyer_corrections
        (order_id,revision,command_id,actor,reason,recorded_ms,customer_id,account_id,company_id,membership_id)
        SELECT order_id,revision,$3,$4,$5,$6,customer_id,account_id,company_id,membership_id
        FROM baskrel_orders.purchase_buyers
        WHERE order_id=$1 AND revision=$2 AND customer_id IS NOT NULL AND NOT pending_counter")
        .bind(c.order_id).bind(c.expected_revision).bind(c.command_id).bind(staff)
        .bind(reason).bind(now_ms).execute(&mut **tx).await?;
    if saved.rows_affected() == 0 {
        return Err(Error::Stale);
    }
    sqlx::query(
        "UPDATE baskrel_orders.purchase_buyers
        SET revision=revision+1,customer_id=$2,account_id=NULL,company_id=$3,membership_id=$4
        WHERE order_id=$1",
    )
    .bind(c.order_id)
    .bind(customer)
    .bind(company)
    .bind(membership)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}
