//! Revision-zero grouped purchases. The host owns authorization and current stock checks.
use crate::{Currency, Error, OrderMeta, Tx};
use baskrel_cart::{Applied, Kind, Quote, QuotedLine, Totals, grouped_basket::*};
use baskrel_catalog::bundle::{GroupedDefinition, PreparedGrouped};
use baskrel_orders::{Order, Stamp};
use baskrel_tax::{Assessment, Component, RoundAt};
use baskrel_values::{ExactAmount, Money, Quantity};
use std::collections::{BTreeMap, BTreeSet};

/// Trusted accepted inputs, not a shopper request. Keep the original on retry.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Sale {
    pub definitions: Vec<GroupedDefinition>,
    pub items: Vec<GroupedItem>,
    pub loose: Vec<LooseItem>,
    pub sharing: Vec<Vec<u64>>,
    pub eligible: BTreeSet<i64>,
    pub remaining: Vec<((i64, i64), i64)>,
}
#[derive(Debug)]
pub struct History {
    /// Original quote IDs in flattened grouped charge order, then one per shared parent.
    pub financial_ids: Vec<u64>,
    pub sale: Sale,
    pub receipt: Receipt,
}
fn invalid<T>(_: T) -> Error {
    Error::Invalid
}

fn consistent<K: Ord>(facts: impl Iterator<Item = (K, u64)>) -> bool {
    let mut seen = BTreeMap::new();
    for (id, revision) in facts {
        if seen.insert(id, revision).is_some_and(|old| old != revision) {
            return false;
        }
    }
    true
}

impl Sale {
    pub fn receipt(&self) -> Result<Receipt, Error> {
        let terms = || self.items.iter().map(|i| &i.terms);
        if self.items.is_empty()
            || self.items.len() > 4096
            || self.loose.len() > 4096
            || !consistent(terms().flat_map(|t| t.revisions.iter().copied()))
            || !consistent(terms().flat_map(|t| t.offer_revisions.iter().copied()))
            || !consistent(terms().flat_map(|t| t.charges.iter().filter_map(|c| c.offer_revision)))
        {
            return Err(Error::Invalid);
        }
        let catalog = PreparedGrouped::new(self.definitions.clone()).map_err(invalid)?;
        let mut basket = Basket::new();
        let mut current = Vec::new();
        for item in &self.items {
            let auth = Authorization {
                selection: item.selection.clone(),
                units: item.units,
                terms: item.terms.clone(),
            };
            basket
                .put_authorized(&catalog, item.clone(), Some(&auth), false)
                .map_err(invalid)?;
            current.push((item.id, item.terms.clone()));
        }
        let remaining: BTreeMap<_, _> = self.remaining.iter().copied().collect();
        if basket.lines() != self.items || remaining.len() != self.remaining.len() {
            return Err(Error::Invalid);
        }
        let groups: Vec<_> = self.sharing.iter().map(Vec::as_slice).collect();
        basket
            .receipt_with_sharing(
                &catalog,
                &current,
                &Availability {
                    eligible: &self.eligible,
                    remaining: &remaining,
                },
                &self.loose,
                RoundAt::Line,
                &groups,
            )
            .map_err(invalid)
    }
    /// Build the original order with one custom line per contribution, then shared lines and loose goods.
    pub fn order<C: Currency>(&self, currency: C, stamp: Stamp) -> Result<Order<C, i64>, Error> {
        Order::new(financial(&self.receipt()?, currency)?, stamp).map_err(Into::into)
    }
}
fn financial<C: Currency>(r: &Receipt, c: C) -> Result<Quote<C, i64>, Error> {
    if c.code().as_bytes() != r.net.currency {
        return Err(Error::Invalid);
    }
    let money = |v| Money::from_minor(v, c);
    let mut lines = Vec::new();
    let mut discount = money(0);
    let mut total = ExactAmount::from(discount);
    let mut next = 1u64;
    for (_, q) in &r.grouped {
        for charge in &q.charges {
            while r.loose_items.iter().any(|i| i.id == next) {
                next += 1;
            }
            let line = convert(&charge.quoted, next, c)?;
            next += 1;
            discount = discount.checked_add(line.discount).map_err(invalid)?;
            total = total.checked_add(line.reduction).map_err(invalid)?;
            lines.push(line);
        }
    }
    for shared in &r.shared {
        while r.loose_items.iter().any(|i| i.id == next) {
            next += 1;
        }
        let mut source = shared
            .units
            .first()
            .ok_or(Error::Invalid)?
            .charge
            .quoted
            .clone();
        source.assessment = shared.assessment.clone();
        let Kind::Custom {
            ref mut quantity, ..
        } = source.kind
        else {
            return Err(Error::Invalid);
        };
        quantity.thousandths = i64::try_from(shared.units.len())
            .map_err(invalid)?
            .checked_mul(1000)
            .ok_or(Error::Invalid)?;
        for unit in shared.units.iter().skip(1) {
            let q = &unit.charge.quoted;
            source.base = source.base.checked_add(q.base).map_err(invalid)?;
            source.reduction = source.reduction.checked_add(q.reduction).map_err(invalid)?;
            source.discount = source.discount.checked_add(q.discount).map_err(invalid)?;
        }
        let line = convert(&source, next, c)?;
        next += 1;
        discount = discount.checked_add(line.discount).map_err(invalid)?;
        total = total.checked_add(line.reduction).map_err(invalid)?;
        lines.push(line);
    }
    if let Some(loose) = &r.loose {
        for line in &loose.lines {
            lines.push(convert(line, line.id, c)?);
        }
    }
    let net = money(r.net.minor);
    Ok(Quote {
        lines,
        promotion: Applied::PerLine {
            total,
            settled: None,
        },
        rounding: RoundAt::Line,
        totals: Totals {
            merchandise: net.checked_add(discount).map_err(invalid)?,
            discount,
            shipping: money(0),
            fees: money(0),
            net,
            tax: money(r.tax.minor),
            gross: money(r.gross.minor),
        },
    })
}
fn convert<C: Currency>(
    l: &QuotedLine<[u8; 3], ()>,
    id: u64,
    c: C,
) -> Result<QuotedLine<C, i64>, Error> {
    let m = |v: Money<[u8; 3]>| Money::from_minor(v.minor, c);
    let a = &l.assessment;
    let kind = match l.kind {
        Kind::Custom {
            unit_price,
            quantity,
            discountable,
            ..
        } => Kind::Custom {
            unit_price: m(unit_price.price).per(1),
            quantity: Quantity::from_thousandths(quantity.thousandths, 1),
            discountable,
            returnable: false,
        },
        Kind::Product {
            unit_price,
            quantity,
            eligible,
        } => Kind::Product {
            unit_price: m(unit_price.price).per(1),
            quantity: Quantity::from_thousandths(quantity.thousandths, 1),
            eligible,
        },
        _ => return Err(Error::Invalid),
    };
    Ok(QuotedLine {
        id,
        kind,
        base: ExactAmount::from_scaled(l.base.scaled(), c).map_err(invalid)?,
        reduction: ExactAmount::from_scaled(l.reduction.scaled(), c).map_err(invalid)?,
        discount: m(l.discount),
        assessment: Assessment {
            status: a.status,
            net: m(a.net),
            tax: m(a.tax),
            gross: m(a.gross),
            components: a
                .components
                .iter()
                .map(|p| Component {
                    rate: p.rate.clone(),
                    amount: m(p.amount),
                })
                .collect(),
        },
    })
}
fn settlement(r: &Receipt) -> Result<String, Error> {
    serde_json::to_string(&(&r.grouped, &r.shared)).map_err(invalid)
}
/// Return true for a fresh acceptance and false for an exact retry. Roll back on any error.
pub async fn accept_grouped<C: Currency>(
    tx: &mut Tx<'_>,
    id: i64,
    meta: &OrderMeta,
    order: &Order<C, i64>,
    sale: &Sale,
    counter_customer: Option<i64>,
) -> Result<bool, Error> {
    let receipt = sale.receipt()?;
    if financial(&receipt, order.original().totals.net.currency)? != *order.original() {
        return Err(Error::Invalid);
    }
    let inputs = serde_json::to_string(sale).map_err(invalid)?;
    let evidence = settlement(&receipt)?;
    if counter_customer.is_some_and(|id| id <= 0) {
        return Err(Error::Invalid);
    }
    let buyer = counter_customer.map(|customer_id| crate::Attribution {
        customer_id,
        account_id: None,
        company_id: None,
        membership_id: None,
    });
    crate::accept_inner(
        tx,
        id,
        meta,
        order,
        &crate::choices::plain(order.original()),
        &[],
        buyer,
        Some((inputs, evidence)),
    )
    .await
}
/// Lock the order and verify revision zero without consulting live offers. Missing or legacy orders return None.
pub async fn grouped_history<C: Currency>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
) -> Result<Option<History>, Error> {
    let Some((_, order)) = crate::original_optional::<C, i64>(tx, id, currency).await? else {
        return Ok(None);
    };
    verified_history(tx, id, currency, order.original()).await
}

// The caller holds the order lock or reads a repeatable snapshot.
pub(crate) async fn verified_history<C: Currency>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    original: &Quote<C, i64>,
) -> Result<Option<History>, Error> {
    let saved: Option<(String, String)> = sqlx::query_as(
        "SELECT inputs, settlement FROM baskrel_orders.grouped_sales WHERE order_id=$1 AND format=1",
    ).bind(id).fetch_optional(&mut **tx).await?;
    let Some((inputs, evidence)) = saved else {
        return Ok(None);
    };
    let sale: Sale = serde_json::from_str(&inputs).map_err(invalid)?;
    let receipt = sale.receipt()?;
    if settlement(&receipt)? != evidence || financial(&receipt, currency)? != *original {
        return Err(Error::Invalid);
    }
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT g.line_id::text FROM baskrel_orders.grouped_lines g
         JOIN baskrel_orders.quote_lines q USING(order_id,revision,line_id)
         WHERE g.order_id=$1 ORDER BY q.line_index",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    let financial_ids: Vec<_> = original
        .lines
        .iter()
        .filter(|l| matches!(l.kind, Kind::Custom { .. }))
        .map(|l| l.id)
        .collect();
    if !financial_ids.iter().map(u64::to_string).eq(ids) {
        return Err(Error::Invalid);
    }
    Ok(Some(History {
        sale,
        receipt,
        financial_ids,
    }))
}
