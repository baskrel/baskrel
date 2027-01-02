//! Store revenue and contributing orders from one repeatable-read snapshot.
use crate::{Currency, Error};
use baskrel_cart::{Kind as Line, Quote};
use baskrel_orders::{Action, Order, payments::Kind as Tender};
use baskrel_reports::comparisons::{self, Baseline, Change, Grain, Series};
use baskrel_reports::{
    Calculation, Column, Definition, Fact, Kind, Operation, Schema, Table,
    metrics::{self, Charges, Credit, Event, History, Revision},
};
pub use baskrel_reports::{
    Cell,
    metrics::{Basis, View},
};
use sqlx::{Connection, PgConnection};
use std::collections::BTreeMap;
use std::ops::Range;

pub struct Query {
    pub store: u64,
    pub period: Range<i64>,
    pub scale: u8,
    pub channel: Option<String>,
    pub basis: Basis,
    pub view: View,
}
impl Query {
    /// Use trusted currency precision and half-open recording times in milliseconds.
    pub fn new(store: u64, period: Range<i64>, scale: u8) -> Self {
        Self {
            channel: None,
            store,
            period,
            scale,
            basis: Basis::Paid,
            view: View::Activity,
        }
    }
}
pub struct Snapshot {
    pub revenue: Table,
    pub orders: Table,
}

impl Snapshot {
    /// Offset into the full filtered result, ordered by numeric order ID.
    pub fn page(&self, offset: usize, limit: usize) -> Result<&[Vec<Cell>], Error> {
        if limit == 0 {
            return Err(Error::Invalid);
        }
        let n = self.orders.rows.len();
        Ok(&self.orders.rows[offset.min(n)..offset.saturating_add(limit).min(n)])
    }
}
fn charges<C>(quote: &Quote<C, i64>) -> Charges {
    let t = &quote.totals;
    Charges {
        merchandise: t.merchandise.minor,
        discounts: t.discount.minor,
        shipping: t.shipping.minor,
        fees: t.fees.minor,
        tax: t.tax.minor,
    }
}
pub(crate) fn history<C: Currency>(
    store: u64,
    id: u64,
    order: &Order<C, i64>,
) -> Result<History, Error> {
    let original = order.original();
    let mut revisions = Vec::new();
    for (i, r) in order.history().iter().enumerate() {
        let mut credit = Credit::default();
        for c in &r.credits {
            let amount = match order.line_kind(c.line_id)? {
                Line::Shipping(_) => &mut credit.shipping,
                Line::Fee(_) => &mut credit.fees,
                _ => &mut credit.merchandise,
            };
            *amount = amount
                .checked_sub(c.amount.net.minor)
                .ok_or(Error::Invalid)?;
            credit.tax = credit
                .tax
                .checked_sub(c.amount.tax.minor)
                .ok_or(Error::Invalid)?;
        }
        let payment = match &r.action {
            Action::Payment(p) => Some(*p),
            action => match action.payment_resolution() {
                Some((kind, res)) => res
                    .reference(kind)
                    .map_err(|_| Error::Invalid)?
                    .map(|_| res.attempt.payment(kind)),
                None => None,
            },
        };
        let event = if let Some(p) = payment {
            let id = p.id;
            let minor = p.amount.minor;
            match p.kind {
                Tender::Capture => Event::Capture { id, minor },
                Tender::Refund { capture_id } => Event::Refund {
                    id,
                    capture: capture_id,
                    minor,
                },
            }
        } else {
            match &r.action {
                Action::Complete => Event::Complete,
                Action::Cancel(_) => Event::Cancel(credit),
                Action::Add { quote, .. } => Event::Adjust {
                    added: charges(quote),
                    credit,
                },
                _ if !r.credits.is_empty() => Event::Adjust {
                    added: Charges::default(),
                    credit,
                },
                _ => Event::Unchanged,
            }
        };
        revisions.push(Revision {
            number: i as u64 + 1,
            at_ms: r.stamp.at_ms,
            event,
            gross: r.totals.gross.minor,
        });
    }
    Ok(History {
        store,
        order: id,
        currency: original.totals.gross.currency.code().into(),
        accepted_ms: order.accepted().at_ms,
        quote: charges(original),
        gross: original.totals.gross.minor,
        revisions,
    })
}

fn table(facts: Vec<Fact>) -> Result<Table, Error> {
    let mut fields = vec![
        Column::new("order", "Order", Kind::Text),
        Column::new("currency", "Currency", Kind::Text),
        Column::new("sales", "Sales", Kind::Integer),
        Column::new("payments", "Payments", Kind::Integer),
    ];
    for key in [
        "merchandise",
        "discounts",
        "merchandise_credit",
        "shipping_credit",
        "fee_credit",
        "tax_credit",
        "net_merchandise",
        "shipping",
        "fees",
        "tax",
        "gross",
        "captures",
        "refunds",
        "receipts",
    ] {
        fields.push(Column::new(key, key, Kind::Cents));
    }
    let mut columns = vec![
        "sales".into(),
        "aov".into(),
        "gross".into(),
        "receipts".into(),
    ];
    for f in &fields {
        if !columns.contains(&f.key) {
            columns.push(f.key.clone());
        }
    }
    let def = Definition {
        dataset: "orders".into(),
        columns,
        group_by: vec![],
        labels: Default::default(),
        filters: Default::default(),
        sort: None,
        calculations: vec![Calculation {
            key: "aov".into(),
            op: Operation::Average,
            left: "net_merchandise".into(),
            right: "sales".into(),
        }],
    };
    Schema::new("orders", fields)
        .and_then(|s| s.run(&def, |_| true, facts))
        .map_err(|_| Error::Invalid)
}

// Unlike command replay this path must never lock the store's orders.
pub(crate) async fn load_snapshot<C: Currency>(
    tx: &mut crate::Tx<'_>,
    store: i64,
    id: i64,
    currency: C,
) -> Result<Order<C, i64>, Error> {
    let header: crate::summary::OrderHeaderRow =
        sqlx::query_as(crate::query::GET_ORDER_SUMMARY_SQL)
            .bind(store)
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    if header.currency != currency.code() {
        return Err(Error::Invalid);
    }
    let stamp = crate::Stamp {
        actor: header.actor.try_into().map_err(|_| Error::Invalid)?,
        at_ms: header.accepted_ms,
    };
    let mut order = Order::new(crate::quote::load(tx, id, 0, currency).await?, stamp)?;
    crate::revisions::replay(tx, id, currency, &mut order).await?;
    if header.summary_revision >= 0 {
        header.verify_matches(&order.summary()?)?;
    }
    Ok(order)
}

/// Check current store-wide (`None`) and individual (`Some`) grants before loading histories.
pub async fn read<C: Currency>(
    db: &mut PgConnection,
    currency: C,
    q: &Query,
    allow: impl Fn(u64, Option<u64>, &str) -> bool,
) -> Result<Snapshot, Error> {
    let histories = load(db, currency, q, &allow, &["aov"]).await?;
    snapshot(&histories, currency, q, q.period.clone(), &allow)
}

pub struct Comparison {
    pub current: Series<Snapshot>,
    pub baseline: Series<Snapshot>,
    pub unequal: bool,
    /// Numeric revenue totals available on both sides, keyed by column.
    pub changes: BTreeMap<String, Change>,
}

/// Read both series and their contributing orders under one authorization.
/// Repeat with current authority for each subsequent drill-down request.
pub async fn compare<C: Currency>(
    db: &mut PgConnection,
    currency: C,
    q: &Query,
    zone: &str,
    grain: Grain,
    baseline: Baseline,
    allow: impl Fn(u64, Option<u64>, &str) -> bool,
) -> Result<Comparison, Error> {
    let plan =
        comparisons::plan(zone, q.period.clone(), grain, baseline).map_err(|_| Error::Invalid)?;
    let histories = load(db, currency, q, &allow, &["aov", "comparison"]).await?;
    let report = |period| snapshot(&histories, currency, q, period, &allow);
    let current = plan.current.series(report)?;
    let baseline = plan.baseline.series(report)?;
    let revenue = &current.total.revenue;
    let changes = revenue
        .columns
        .iter()
        .zip(&revenue.totals)
        .zip(&baseline.total.revenue.totals)
        .filter_map(|((col, a), b)| match (a, b) {
            (Cell::Number(a), Cell::Number(b)) => Some((col.key.clone(), Change::between(*a, *b))),
            _ => None,
        })
        .collect();
    Ok(Comparison {
        current,
        baseline,
        unequal: plan.unequal,
        changes,
    })
}

pub(crate) async fn begin<'a, C: Currency>(
    db: &'a mut PgConnection,
    currency: C,
    q: &Query,
    allow: &impl Fn(u64, Option<u64>, &str) -> bool,
    keys: &[&str],
) -> Result<(crate::Tx<'a>, i64, Vec<i64>), Error> {
    let store = crate::summary::validate_positive_u64(q.store)?;
    let permitted = |id| {
        metrics::REQUIRED
            .iter()
            .copied()
            .chain(["channel"])
            .chain(keys.iter().copied())
            .all(|k| allow(q.store, id, k))
    };
    if !permitted(None) {
        return Err(Error::Unauthorized);
    }
    if q.scale != 2 || q.period.is_empty() || currency.code().trim().is_empty() {
        return Err(Error::Invalid);
    }
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT order_id FROM baskrel_orders.orders
         WHERE store_id=$1 AND ($2::text IS NULL OR channel=$2) ORDER BY order_id",
    )
    .bind(store)
    .bind(&q.channel)
    .fetch_all(&mut *tx)
    .await?;
    if !ids.iter().all(|id| permitted(Some(*id as u64))) {
        return Err(Error::Unauthorized);
    }
    Ok((tx, store, ids))
}

async fn load<C: Currency>(
    db: &mut PgConnection,
    currency: C,
    q: &Query,
    allow: &impl Fn(u64, Option<u64>, &str) -> bool,
    additional: &[&str],
) -> Result<Vec<History>, Error> {
    let (mut tx, store, ids) = begin(db, currency, q, allow, additional).await?;
    let mut histories = Vec::with_capacity(ids.len());
    for id in ids {
        let order = load_snapshot(&mut tx, store, id, currency).await?;
        histories.push(history(q.store, id as u64, &order)?);
    }
    tx.commit().await?;
    Ok(histories)
}

fn snapshot<C: Currency>(
    histories: &[History],
    currency: C,
    q: &Query,
    period: Range<i64>,
    allow: &impl Fn(u64, Option<u64>, &str) -> bool,
) -> Result<Snapshot, Error> {
    let mut facts = vec![];
    for h in histories {
        let id = h.order;
        let r = metrics::reconcile(
            q.store,
            currency.code(),
            h,
            period.clone(),
            q.basis,
            q.view,
            |s, i, k| allow(s, Some(i), k),
        )
        .map_err(|e| match e {
            metrics::Error::Denied => Error::Unauthorized,
            _ => Error::Invalid,
        })?;
        let amounts = [
            r.sales,
            r.payments,
            r.merchandise,
            r.discounts,
            r.credit.merchandise,
            r.credit.shipping,
            r.credit.fees,
            r.credit.tax,
            r.net_merchandise,
            r.shipping,
            r.fees,
            r.tax,
            r.gross,
            r.captures,
            r.refunds,
            r.receipts,
        ];
        if amounts.iter().all(|n| *n == 0) {
            continue;
        }
        let mut cells = vec![Cell::Text(id.to_string()), Cell::Text(r.currency)];
        cells.extend(amounts.map(Cell::Number));
        facts.push(Fact {
            id: id.to_string(),
            cells,
        });
    }
    let orders = table(facts)?;
    let (columns, totals): (Vec<_>, Vec<_>) = orders
        .columns
        .iter()
        .zip(&orders.totals)
        .filter(|(col, _)| col.key != "order")
        .map(|(col, total)| {
            let value = if col.key == "currency" {
                Cell::Text(currency.code().into())
            } else {
                total.clone()
            };
            (col.clone(), value)
        })
        .unzip();
    let revenue = Table {
        columns,
        rows: vec![totals.clone()],
        totals,
    };
    Ok(Snapshot { orders, revenue })
}
