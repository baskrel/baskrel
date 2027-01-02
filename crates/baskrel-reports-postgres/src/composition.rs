//! Accepted grouped goods only. Never join these rows to individual financial charges.
use crate::{Error, Tx, positive};
use baskrel_catalog::bundle::{ChoiceTarget, GroupedDefinition, GroupedSelection};
use baskrel_orders_postgres::{
    Currency,
    grouped::{History, grouped_history},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Basket {
    pub store: u64,
    pub order: i64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Source {
    Parent(i64),
    Stock(i64),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rate {
    pub minor: i64,
    pub currency: String,
    pub unit: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Report,
    Composition,
    Cost,
    Returns,
    Variant(Source),
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Identity {
    /// Original grouped basket line, not a financial line.
    pub line: u64,
    pub unit: u32,
    pub path: Vec<usize>,
    pub occurrence: Vec<u32>,
}
#[derive(Debug)]
pub struct Returned {
    pub revision: i64,
    pub disposition: String,
}
#[derive(Debug)]
pub struct Part {
    /// Physical stock only. A credited parent does not recover packaging.
    pub returned: Option<Returned>,
    pub id: Identity,
    pub source: Source,
    pub location: Option<i64>,
    pub thousandths: i64,
    pub rate: Option<Rate>,
    pub cost: Option<i64>,
}
#[derive(Debug)]
pub struct Report {
    pub parts: Vec<Part>,
    /// Original cost before recovery; unknown if any source is missing.
    pub total: Option<i64>,
}

fn expand(
    defs: &[GroupedDefinition],
    node: &GroupedSelection,
    id: Identity,
    parts: &mut Vec<Part>,
) -> Result<(), Error> {
    let def = defs
        .iter()
        .find(|d| d.parent_variant_id == node.parent_variant_id)
        .ok_or(Error::Invalid)?;
    parts.push(Part {
        returned: None,
        id: id.clone(),
        source: Source::Parent(node.parent_variant_id),
        location: None,
        thousandths: 1000,
        rate: None,
        cost: None,
    });
    for (index, pick) in node.picks.iter().enumerate() {
        let choice = def
            .groups
            .iter()
            .find(|g| g.id == pick.group_id)
            .and_then(|g| g.choices.iter().find(|c| c.variant_id == pick.variant_id))
            .ok_or(Error::Invalid)?;
        for n in 0..pick.count {
            let mut child = id.clone();
            child.path.push(index);
            child.occurrence.push(n);
            match (&choice.target, &pick.nested) {
                (ChoiceTarget::Grouped, Some(nested)) => expand(defs, nested, child, parts)?,
                (
                    ChoiceTarget::Physical {
                        location_id,
                        stock_variant_id,
                        quantity_thousandths,
                    },
                    None,
                ) => parts.push(Part {
                    returned: None,
                    id: child,
                    source: Source::Stock(*stock_variant_id),
                    location: Some(*location_id),
                    thousandths: *quantity_thousandths,
                    rate: None,
                    cost: None,
                }),
                _ => return Err(Error::Invalid),
            }
        }
    }
    Ok(())
}
fn contents(h: &History) -> Result<Vec<Part>, Error> {
    let mut parts = vec![];
    let mut add = |line, unit, selection| {
        expand(
            &h.sale.definitions,
            selection,
            Identity {
                line,
                unit,
                path: vec![],
                occurrence: vec![],
            },
            &mut parts,
        )
    };
    for (line, q) in &h.receipt.grouped {
        for unit in 0..q.units {
            add(*line, unit, &q.selection)?;
        }
    }
    for shared in &h.receipt.shared {
        for u in &shared.units {
            add(u.line_id, u.unit, &u.selection)?;
        }
    }
    parts.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(parts)
}
async fn history<C: Currency>(
    tx: &mut Tx<'_>,
    key: Basket,
    c: C,
) -> Result<(History, bool), Error> {
    let fresh: Option<bool> = sqlx::query_scalar(
        "SELECT q.introduced_in=pg_current_xact_id_if_assigned()
         FROM baskrel_orders.orders o JOIN baskrel_orders.quotes q USING(order_id)
         WHERE o.store_id=$1 AND o.order_id=$2 AND o.currency=$3 AND q.revision=0
         FOR UPDATE OF o",
    )
    .bind(positive(key.store)?)
    .bind(key.order)
    .bind(c.code())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    let h = grouped_history(tx, key.order, c)
        .await
        .map_err(|_| Error::Invalid)?
        .ok_or(Error::Invalid)?;
    Ok((h, fresh == Some(true)))
}
/// Trusted checkout only. Resolve per stock unit and incremental parent each
/// from locked store records, including explicit zero for no extra charge.
pub async fn snapshot<C: Currency>(
    tx: &mut Tx<'_>,
    key: Basket,
    c: C,
    resolve: impl Fn(Source) -> Option<Rate>,
) -> Result<(), Error> {
    let (h, fresh) = history(tx, key, c).await?;
    let mut rates = BTreeMap::new();
    for part in contents(&h)? {
        let source = part.source;
        let rate = rates.entry(source).or_insert_with(|| resolve(source));
        if rate.as_ref().is_some_and(|r| {
            r.minor < 0
                || r.currency != c.code()
                || r.unit.trim().is_empty()
                || matches!(source, Source::Parent(_)) && r.unit != "each"
        }) {
            return Err(Error::Invalid);
        }
    }
    let encoded = serde_json::to_string(&rates.into_iter().collect::<Vec<_>>())
        .map_err(|_| Error::Invalid)?;
    let store = positive(key.store)?;
    let saved: Option<String> = sqlx::query_scalar(
        "SELECT rates FROM baskrel_reports.composition_costs WHERE store=$1 AND order_id=$2",
    )
    .bind(store)
    .bind(key.order)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(old) = saved {
        return if old == encoded {
            Ok(())
        } else {
            Err(Error::Conflict)
        };
    }
    if !fresh {
        return Err(Error::Conflict);
    }
    sqlx::query(
        "INSERT INTO baskrel_reports.composition_costs(store,order_id,rates) VALUES($1,$2,$3)",
    )
    .bind(store)
    .bind(key.order)
    .bind(encoded)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
/// Recheck the whole basket and every source under one active profile.
pub async fn read<C: Currency>(
    tx: &mut Tx<'_>,
    key: Basket,
    c: C,
    allow: impl Fn(Basket, Field) -> bool,
) -> Result<Report, Error> {
    if ![
        Field::Report,
        Field::Composition,
        Field::Cost,
        Field::Returns,
    ]
    .into_iter()
    .all(|f| allow(key, f))
    {
        return Err(Error::Invalid);
    }
    let (h, _) = history(tx, key, c).await?;
    let mut parts = contents(&h)?;
    if !parts.iter().all(|p| allow(key, Field::Variant(p.source))) {
        return Err(Error::Invalid);
    }
    let saved: Option<String> = sqlx::query_scalar(
        "SELECT rates FROM baskrel_reports.composition_costs WHERE store=$1 AND order_id=$2",
    )
    .bind(positive(key.store)?)
    .bind(key.order)
    .fetch_optional(&mut **tx)
    .await?;
    let rates: Vec<(Source, Option<Rate>)> =
        serde_json::from_str(saved.as_deref().unwrap_or("[]")).map_err(|_| Error::Invalid)?;
    let rates: BTreeMap<_, _> = rates.into_iter().collect();
    for part in &mut parts {
        part.rate = rates.get(&part.source).cloned().flatten();
    }
    for unit in parts.chunk_by_mut(|a, b| (a.id.line, a.id.unit) == (b.id.line, b.id.unit)) {
        settle(unit)?;
    }
    let total = parts
        .iter()
        .try_fold(Some(0i64), |sum, p| match (sum, p.cost) {
            (Some(a), Some(b)) => a.checked_add(b).map(Some).ok_or(Error::Invalid),
            _ => Ok(None),
        })?;
    trace_returns(tx, key, c, &mut parts).await?;
    Ok(Report { parts, total })
}

// Round known goods once per configured unit. The index retains canonical
// occurrence order for equal remainders, even after partial credits.
fn settle(parts: &mut [Part]) -> Result<(), Error> {
    let mut residual = 500i128;
    let mut ranked = vec![];
    for (i, p) in parts.iter_mut().enumerate() {
        let Some(rate) = &p.rate else { continue };
        let scaled = i128::from(rate.minor) * i128::from(p.thousandths);
        p.cost = Some(i64::try_from(scaled / 1000).map_err(|_| Error::Invalid)?);
        residual += scaled % 1000;
        ranked.push((std::cmp::Reverse(scaled % 1000), i));
    }
    ranked.sort_unstable();
    for (_, i) in ranked
        .into_iter()
        .take(usize::try_from(residual / 1000).map_err(|_| Error::Invalid)?)
    {
        parts[i].cost = Some(
            parts[i]
                .cost
                .and_then(|n| n.checked_add(1))
                .ok_or(Error::Invalid)?,
        );
    }
    Ok(())
}

// Order replay validates the target, policy, prior shares and settled credit.
// Cross-check physical quantities independently against the committed return.
async fn trace_returns<C: Currency>(
    tx: &mut Tx<'_>,
    key: Basket,
    c: C,
    parts: &mut [Part],
) -> Result<(), Error> {
    use baskrel_cart::grouped_basket::ReturnTarget;
    let order = baskrel_orders_postgres::load::<_, i64>(tx, key.order, c)
        .await
        .map_err(|_| Error::Invalid)?;
    let events: Vec<(i64, String)> = sqlx::query_as(
        "SELECT revision,target
         FROM baskrel_orders.grouped_returns WHERE order_id=$1 ORDER BY revision",
    )
    .bind(key.order)
    .fetch_all(&mut **tx)
    .await?;
    if events.len() != order.grouped_returns().len() {
        return Err(Error::Conflict);
    }
    for ((revision, encoded), target) in events.into_iter().zip(order.grouped_returns()) {
        if serde_json::from_str::<ReturnTarget>(&encoded).map_err(|_| Error::Invalid)? != *target {
            return Err(Error::Conflict);
        }
        let rows: Vec<(i64, i64, i64, String)> = sqlx::query_as(
            "SELECT c.location_id,c.variant_id,c.quantity_thousandths,c.disposition
             FROM baskrel_orders.return_components c
             JOIN baskrel_orders.returns r USING(order_id,revision,request_key,disposition)
             WHERE order_id=$1 AND revision=$2",
        )
        .bind(key.order)
        .bind(revision)
        .fetch_all(&mut **tx)
        .await?;
        let mut goods = BTreeMap::new();
        for (location, variant, qty, disposition) in rows {
            if goods
                .insert((location, variant), (qty, disposition))
                .is_some()
            {
                return Err(Error::Conflict);
            }
        }
        if goods.is_empty() {
            return Err(Error::Conflict);
        }
        for part in parts.iter_mut().filter(|p| p.returned.is_none()) {
            let Source::Stock(variant) = part.source else {
                continue;
            };
            let id = &part.id;
            let selected = match target {
                ReturnTarget::Line(line) => *line == id.line,
                ReturnTarget::Unit { line, unit } => (*line, *unit) == (id.line, id.unit),
                ReturnTarget::Part {
                    line,
                    unit,
                    path,
                    occurrence,
                } => {
                    (*line, *unit) == (id.line, id.unit)
                        && id.path.starts_with(path)
                        && id.occurrence.starts_with(occurrence)
                }
            };
            if selected {
                let (qty, disposition) = goods
                    .get_mut(&(part.location.ok_or(Error::Invalid)?, variant))
                    .ok_or(Error::Conflict)?;
                *qty = qty
                    .checked_sub(part.thousandths)
                    .filter(|q| *q >= 0)
                    .ok_or(Error::Conflict)?;
                part.returned = Some(Returned {
                    revision,
                    disposition: disposition.clone(),
                });
            }
        }
        if goods.values().any(|(q, _)| *q != 0) {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}
