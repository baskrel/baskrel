use crate::{Currency, Error, LineChoices, OrderMeta, OrderStatus, PurchaseLabel, Tx, summary};
use baskrel_companies::{Choice, Purchase};
use baskrel_companies_postgres as companies;
use baskrel_customer_accounts_postgres as accounts;
use baskrel_orders::Order;

#[cfg(feature = "assistant")]
pub(crate) mod assistant;
pub(crate) mod history;

fn company_error(error: companies::Error) -> Error {
    match error {
        companies::Error::Storage(e) => Error::Database(e),
        _ => Error::Unauthorized,
    }
}

pub(crate) fn account_error(error: accounts::Error) -> Error {
    match error {
        accounts::Error::Storage(e) => Error::Database(e),
        _ => Error::Unauthorized,
    }
}

// The first five parameters are identical for pages, counts and single orders.
macro_rules! visible_orders {
    () => {
        "FROM baskrel_orders.orders o
    JOIN baskrel_orders.purchase_buyers b USING (order_id)
    WHERE o.store_id=$1 AND NOT b.pending_counter AND b.company_id IS NOT DISTINCT FROM $3
    AND (($5 AND b.company_id IS NOT NULL)
         OR (b.customer_id=$2 AND b.membership_id IS NOT DISTINCT FROM $4))"
    };
}
use visible_orders;

/// A requested history partition, not authority. Company person IDs here
/// are the store's customer IDs, never account IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuyerContext {
    session: BuyerSession,
    company: Option<(u64, u64)>,
    company_wide: bool,
}

impl From<BuyerSession> for BuyerContext {
    fn from(session: BuyerSession) -> Self {
        Self {
            session,
            company: None,
            company_wide: false,
        }
    }
}

impl BuyerContext {
    async fn authorize(self, tx: &mut Tx<'_>) -> Result<(i64, Option<i64>, Option<i64>), Error> {
        let customer = self.session.customer(tx).await?;
        let Some((company, member)) = self.company else {
            return Ok((customer, None, None));
        };
        companies::verify_current_membership(
            tx,
            baskrel_companies::Buyer {
                store: self.session.store,
                person: customer as u64,
            },
            company,
            member,
            self.company_wide
                .then_some(baskrel_companies::Permission::ViewCompanyOrders),
        )
        .await
        .map_err(company_error)?;
        Ok((customer, Some(company as i64), Some(member as i64)))
    }
}

/// From a server-authenticated session, never from the order request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuyerSession {
    pub store: u64,
    pub account: u64,
    pub revision: u64,
}

impl BuyerSession {
    /// Select this membership's own history. A bare session remains personal.
    pub fn company(self, company: u64, membership: u64) -> BuyerContext {
        BuyerContext {
            session: self,
            company: Some((company, membership)),
            company_wide: false,
        }
    }

    /// Request all buyers' orders in one company. Each read requires the
    /// selected membership's current `ViewCompanyOrders` permission.
    pub fn company_orders(self, company: u64, membership: u64) -> BuyerContext {
        BuyerContext {
            company_wide: true,
            ..self.company(company, membership)
        }
    }
    async fn customer(self, tx: &mut Tx<'_>) -> Result<i64, Error> {
        let account =
            accounts::verify_session_revision(tx, self.store, self.account, self.revision)
                .await
                .map_err(account_error)?;
        summary::validate_positive_u64(account.customer_id)
    }
}

/// Accept reviewed lines for a verified customer. For company orders supply
/// the reviewed purchase for the verified customer ID. Recheck it against
/// locked company records at database time. A personal order uses `None`.
#[allow(clippy::too_many_arguments)]
pub async fn accept_for_buyer<C: Currency, U: Copy + Eq + Into<i64> + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    meta: &OrderMeta,
    order: &Order<C, U>,
    lines: &LineChoices,
    labels: &[PurchaseLabel],
    session: BuyerSession,
    company: Option<Purchase>,
) -> Result<bool, Error> {
    if session.store != meta.store_id {
        return Err(Error::Unauthorized);
    }
    let customer = session.customer(tx).await?;
    let (company, membership) = match company {
        None => (None, None),
        Some(reviewed) => {
            let scope = reviewed.scope();
            if scope.buyer.store != session.store || scope.buyer.person != customer as u64 {
                return Err(Error::Unauthorized);
            }
            let (Choice::Company(company), Some(member)) = (scope.choice, scope.membership) else {
                return Err(Error::Invalid);
            };
            let current = companies::current_purchase(tx, scope.buyer, company)
                .await
                .map_err(company_error)?;
            if current != reviewed {
                return Err(Error::Unauthorized);
            }
            (
                Some(summary::validate_positive_u64(company)?),
                Some(summary::validate_positive_u64(member)?),
            )
        }
    };
    let buyer = crate::Attribution {
        customer_id: customer,
        account_id: Some(summary::validate_positive_u64(session.account)?),
        company_id: company,
        membership_id: membership,
    };
    crate::accept_inner(tx, id, meta, order, lines, labels, Some(buyer), None).await
}

#[derive(Clone, Copy, Debug)]
pub enum PurchaseRef<'a> {
    Id(i64),
    Number(&'a str),
}

/// Buyer order facts only. Excludes staff evidence and commercial customer IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuyerOrder {
    pub order_id: i64,
    pub order_number: Option<String>,
    pub accepted_ms: i64,
    pub channel: Option<String>,
    pub status: OrderStatus,
    pub currency: String,
    pub gross_minor: i64,
    pub tax_minor: i64,
    pub balance_minor: i64,
}

/// An invalid or revoked membership returns `Error::Unauthorized`. Within
/// an authorized context, missing and out-of-scope purchases return `Ok(None)`.
pub async fn buyer_order(
    tx: &mut Tx<'_>,
    session: impl Into<BuyerContext>,
    reference: PurchaseRef<'_>,
) -> Result<Option<BuyerOrder>, Error> {
    Ok(authorized_summary(tx, session.into(), reference)
        .await?
        .map(project))
}

pub(crate) async fn authorized_summary(
    tx: &mut Tx<'_>,
    session: BuyerContext,
    reference: PurchaseRef<'_>,
) -> Result<Option<summary::OrderSummary>, Error> {
    let (customer, company, member) = session.authorize(tx).await?;
    let (id, number) = match reference {
        PurchaseRef::Id(id) => (Some(id), None),
        PurchaseRef::Number(number) => (None, Some(number)),
    };
    let sql = concat!(
        "SELECT o.* ",
        visible_orders!(),
        " AND (o.order_id=$6 OR o.order_number=$7)"
    );
    let row: Option<summary::OrderHeaderRow> = sqlx::query_as(sql)
        .bind(summary::validate_positive_u64(session.session.store)?)
        .bind(customer)
        .bind(company)
        .bind(member)
        .bind(session.company_wide)
        .bind(id)
        .bind(number)
        .fetch_optional(&mut **tx)
        .await?;
    row.map(summary::OrderHeaderRow::into_summary).transpose()
}

pub(crate) fn project(order: summary::OrderSummary) -> BuyerOrder {
    BuyerOrder {
        order_id: order.order_id,
        order_number: order.order_number,
        accepted_ms: order.accepted_ms,
        channel: order.channel,
        status: order.status,
        currency: order.currency,
        gross_minor: order.gross_minor,
        tax_minor: order.tax_minor,
        balance_minor: order.balance_minor,
    }
}
