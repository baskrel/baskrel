//! Private, append-only standard costs. Authorize inside the store authority lock.
use crate::classification::LineKey;
use crate::{Error, Tx, positive};
use sqlx::Row;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Variant {
    pub store: u64,
    pub id: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Variant(Variant),
    Line(LineKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grant {
    Read,
    Write,
    Report,
    OrderLine,
    Merchandise,
    Profit,
    Correct,
    Audit,
}

#[derive(Clone, Copy, Debug)]
pub struct Edit<'a> {
    pub expected: i64,
    pub actor: u64,
    pub request: i64,
    pub amount: i64,
    pub currency: &'a str,
    pub unit: &'a str,
    pub reason: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cost {
    pub revision: i64,
    pub amount: i64,
    pub currency: String,
    pub unit: String,
}
impl Variant {
    fn stream(self) -> String {
        format!("variant:{}", self.id)
    }
    async fn basis(self, tx: &mut Tx<'_>) -> Result<(String, String), Error> {
        sqlx::query_as(
            "SELECT convert_from(currency,'UTF8'),selling_unit
        FROM baskrel_catalog.variants WHERE store=$1 AND variant_id=$2 FOR UPDATE",
        )
        .bind(positive(self.store)?)
        .bind(self.id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Invalid)
    }
}

async fn latest(tx: &mut Tx<'_>, store: u64, stream: &str) -> Result<Option<Cost>, Error> {
    let row = sqlx::query(
        "SELECT revision,amount,currency,unit
        FROM baskrel_reports.cost_edits
        WHERE store=$1 AND stream=$2 ORDER BY revision DESC LIMIT 1",
    )
    .bind(positive(store)?)
    .bind(stream)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|r| {
        Ok(Cost {
            revision: r.try_get("revision")?,
            amount: r.try_get("amount")?,
            currency: r.try_get("currency")?,
            unit: r.try_get("unit")?,
        })
    })
    .transpose()
}

/// Read a private variant standard under the catalogue cost read grant.
pub async fn standard(
    tx: &mut Tx<'_>,
    v: Variant,
    allow: impl Fn(Target, Grant) -> bool,
) -> Result<Option<Cost>, Error> {
    if !allow(Target::Variant(v), Grant::Read) {
        return Err(Error::Invalid);
    }
    let basis: (String, String) = sqlx::query_as(
        "SELECT convert_from(currency,'UTF8'),selling_unit
        FROM baskrel_catalog.variants WHERE store=$1 AND variant_id=$2",
    )
    .bind(positive(v.store)?)
    .bind(v.id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    let cost = latest(tx, v.store, &v.stream()).await?;
    if cost
        .as_ref()
        .is_some_and(|c| c.currency != basis.0 || c.unit != basis.1)
    {
        return Err(Error::Conflict);
    }
    Ok(cost)
}

/// Write without disclosing the previous amount. Request IDs are per variant.
pub async fn set(
    tx: &mut Tx<'_>,
    v: Variant,
    e: Edit<'_>,
    allow: impl Fn(Target, Grant) -> bool,
) -> Result<(), Error> {
    if !allow(Target::Variant(v), Grant::Write) {
        return Err(Error::Invalid);
    }
    let basis = v.basis(tx).await?;
    append(tx, v.store, &v.stream(), basis, e).await
}
// Caller holds the stream's source row lock. A replay must match all terms.
async fn append(
    tx: &mut Tx<'_>,
    store: u64,
    stream: &str,
    basis: (String, String),
    e: Edit<'_>,
) -> Result<(), Error> {
    if e.amount < 0
        || e.request <= 0
        || e.expected < 0
        || e.reason.trim().is_empty()
        || e.reason.len() > 512
        || basis.0 != e.currency
        || basis.1 != e.unit
    {
        return Err(Error::Invalid);
    }
    let revision = e.expected.checked_add(1).ok_or(Error::Invalid)?;
    let current = latest(tx, store, stream).await?.map_or(0, |c| c.revision);
    let matches: Option<bool> = sqlx::query_scalar(
        "SELECT revision=$4 AND actor=$5 AND amount=$6 AND currency=$7 AND unit=$8 AND reason=$9
        FROM baskrel_reports.cost_edits
        WHERE store=$1 AND stream=$2 AND request=$3",
    )
    .bind(positive(store)?)
    .bind(stream)
    .bind(e.request)
    .bind(revision)
    .bind(positive(e.actor)?)
    .bind(e.amount)
    .bind(e.currency)
    .bind(e.unit)
    .bind(e.reason)
    .fetch_optional(&mut **tx)
    .await?;
    if matches == Some(true) {
        return Ok(());
    }
    if matches.is_some() || current != e.expected {
        return Err(Error::Conflict);
    }
    sqlx::query(
        "INSERT INTO baskrel_reports.cost_edits
        (store,stream,request,revision,actor,amount,currency,unit,reason)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(positive(store)?)
    .bind(stream)
    .bind(e.request)
    .bind(revision)
    .bind(positive(e.actor)?)
    .bind(e.amount)
    .bind(e.currency)
    .bind(e.unit)
    .bind(e.reason)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn stream(k: LineKey) -> String {
    format!("line:{}:{}:{}", k.order, k.revision, k.line)
}

/// Trusted checkout only, immediately after classification::record. Resolve the
/// order unit ID using the store's stable selling-unit dictionary.
pub async fn snapshot<'a>(
    tx: &mut Tx<'_>,
    k: LineKey,
    unit: impl FnOnce(i64) -> Option<&'a str>,
) -> Result<(), Error> {
    let row = sqlx::query(
        "SELECT o.currency,l.unit,c.variant_id,q.introduced_in=pg_current_xact_id() fresh,s.variant
        FROM baskrel_orders.quotes q
        JOIN baskrel_orders.quote_lines l USING(order_id,revision)
        JOIN baskrel_orders.line_classifications c USING(order_id,revision,line_id)
        JOIN baskrel_orders.orders o USING(order_id)
        LEFT JOIN baskrel_reports.sale_costs s ON
            (s.store,s.order_id,s.revision,s.line_id)=
            (o.store_id,l.order_id,l.revision,l.line_id)
        WHERE o.store_id=$1 AND o.order_id=$2 AND l.revision=$3 AND l.line_id=$4::text::numeric
        AND l.kind='product' AND o.revision>=l.revision",
    )
    .bind(positive(k.store)?)
    .bind(k.order)
    .bind(k.revision)
    .bind(k.line.to_string())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    let v = Variant {
        store: k.store,
        id: row.try_get("variant_id")?,
    };
    if let Some(id) = row.try_get::<Option<i64>, _>("variant")? {
        return if id == v.id {
            Ok(())
        } else {
            Err(Error::Conflict)
        };
    }
    if row.try_get::<Option<bool>, _>("fresh")? != Some(true) {
        return Err(Error::Conflict);
    }
    let (currency, label) = v.basis(tx).await?;
    if currency != row.try_get::<String, _>("currency")?
        || unit(row.try_get("unit")?) != Some(label.as_str())
    {
        return Err(Error::Invalid);
    }
    let c = latest(tx, v.store, &v.stream()).await?;
    if c.as_ref()
        .is_some_and(|c| c.currency != currency || c.unit != label)
    {
        return Err(Error::Conflict);
    }
    sqlx::query(
        "INSERT INTO baskrel_reports.sale_costs
        (store,order_id,revision,line_id,variant,currency,unit,standard_revision,amount)
        VALUES($1,$2,$3,$4::text::numeric,$5,$6,$7,$8,$9)",
    )
    .bind(positive(k.store)?)
    .bind(k.order)
    .bind(k.revision)
    .bind(k.line.to_string())
    .bind(v.id)
    .bind(currency)
    .bind(label)
    .bind(c.as_ref().map(|c| c.revision))
    .bind(c.map(|c| c.amount))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Original,
    Corrected,
}

#[derive(Debug)]
pub struct Sale {
    pub variant: Variant,
    pub currency: String,
    pub unit: String,
    pub original: Option<i64>,
    pub standard_revision: Option<i64>,
    pub amount: Option<i64>,
    pub corrections: i64,
}
fn authorize(
    k: LineKey,
    grants: &[Grant],
    allow: &impl Fn(Target, Grant) -> bool,
) -> Result<(), Error> {
    if grants.iter().all(|g| allow(Target::Line(k), *g)) {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}

/// A missing snapshot never falls back to live costs.
pub async fn sale(
    tx: &mut Tx<'_>,
    k: LineKey,
    view: View,
    allow: impl Fn(Target, Grant) -> bool,
) -> Result<Option<Sale>, Error> {
    authorize(k, &[Grant::Report, Grant::OrderLine, Grant::Read], &allow)?;
    let r = sqlx::query(
        "SELECT s.*
        FROM baskrel_reports.sale_costs s
        WHERE store=$1 AND order_id=$2 AND revision=$3 AND line_id=$4::text::numeric",
    )
    .bind(positive(k.store)?)
    .bind(k.order)
    .bind(k.revision)
    .bind(k.line.to_string())
    .fetch_optional(&mut **tx)
    .await?;
    let Some(r) = r else { return Ok(None) };
    let variant = Variant {
        store: k.store,
        id: r.try_get("variant")?,
    };
    if !allow(Target::Variant(variant), Grant::Read) {
        return Err(Error::Invalid);
    }
    let original = r.try_get("amount")?;
    let edit = if view == View::Corrected {
        latest(tx, k.store, &stream(k)).await?
    } else {
        None
    };
    Ok(Some(Sale {
        variant,
        currency: r.try_get("currency")?,
        unit: r.try_get("unit")?,
        original,
        standard_revision: r.try_get("standard_revision")?,
        amount: edit.as_ref().map(|c| c.amount).or(original),
        corrections: edit.map_or(0, |c| c.revision),
    }))
}

/// Append a replacement unit amount; expected counts prior corrections only.
pub async fn correct(
    tx: &mut Tx<'_>,
    k: LineKey,
    e: Edit<'_>,
    allow: impl Fn(Target, Grant) -> bool,
) -> Result<(), Error> {
    authorize(k, &[Grant::Correct], &allow)?;
    let s = sale(tx, k, View::Original, &allow)
        .await?
        .ok_or(Error::Invalid)?;
    if !allow(Target::Variant(s.variant), Grant::Write) {
        return Err(Error::Invalid);
    }
    sqlx::query(
        "SELECT
        FROM baskrel_reports.sale_costs
        WHERE store=$1 AND order_id=$2 AND revision=$3 AND line_id=$4::text::numeric FOR UPDATE",
    )
    .bind(positive(k.store)?)
    .bind(k.order)
    .bind(k.revision)
    .bind(k.line.to_string())
    .fetch_one(&mut **tx)
    .await?;
    append(tx, k.store, &stream(k), (s.currency, s.unit), e).await
}

#[derive(Debug)]
pub struct Correction {
    pub revision: i64,
    pub prior: Option<i64>,
    pub amount: i64,
    pub actor: i64,
    pub reason: String,
}

/// Return the audited chain in revision order. Reasons are untrusted text.
pub async fn corrections(
    tx: &mut Tx<'_>,
    k: LineKey,
    allow: impl Fn(Target, Grant) -> bool,
) -> Result<Vec<Correction>, Error> {
    authorize(k, &[Grant::Audit], &allow)?;
    let mut prior = sale(tx, k, View::Original, allow)
        .await?
        .ok_or(Error::Invalid)?
        .original;
    let mut out = vec![];
    for r in sqlx::query(
        "SELECT revision,amount,actor,reason
        FROM baskrel_reports.cost_edits
        WHERE store=$1 AND stream=$2 ORDER BY revision",
    )
    .bind(positive(k.store)?)
    .bind(stream(k))
    .fetch_all(&mut **tx)
    .await?
    {
        let amount = r.try_get("amount")?;
        out.push(Correction {
            revision: r.try_get("revision")?,
            prior,
            amount,
            actor: r.try_get("actor")?,
            reason: r.try_get("reason")?,
        });
        prior = Some(amount);
    }
    Ok(out)
}

#[derive(Debug)]
pub struct Comparison {
    pub net: i64,
    pub cost: Option<i64>,
    pub profit: Option<i64>,
    pub currency: String,
    pub remaining_thousandths: i64,
}

/// Simple retained-quantity comparison, not evidence of physical recovery.
#[cfg(feature = "line-costs")]
pub async fn compare<C: baskrel_orders_postgres::Currency>(
    tx: &mut Tx<'_>,
    k: LineKey,
    currency: C,
    view: View,
    allow: impl Fn(Target, Grant) -> bool,
) -> Result<Comparison, Error> {
    authorize(k, &[Grant::Merchandise, Grant::Profit], &allow)?;
    let saved = sale(tx, k, view, allow).await?;
    let (mut net, mut qty): (i64, i64) = sqlx::query_as(
        "SELECT l.net,l.thousandths
        FROM baskrel_orders.orders o JOIN baskrel_orders.quote_lines l USING(order_id)
        WHERE o.store_id=$1 AND o.order_id=$2 AND l.revision=$3 AND l.line_id=$4::text::numeric
        AND l.kind='product' AND l.revision<=o.revision AND o.currency=$5
        AND (l.revision=0 OR EXISTS(SELECT FROM baskrel_orders.revisions r
            WHERE r.order_id=o.order_id AND r.revision=l.revision AND r.kind='add'))",
    )
    .bind(positive(k.store)?)
    .bind(k.order)
    .bind(k.revision)
    .bind(k.line.to_string())
    .bind(currency.code())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    let order = baskrel_orders_postgres::load::<C, i64>(tx, k.order, currency)
        .await
        .map_err(|_| Error::Invalid)?;
    for c in order
        .history()
        .iter()
        .flat_map(|r| &r.credits)
        .filter(|c| c.line_id == k.line)
    {
        net = net.checked_add(c.amount.net.minor).ok_or(Error::Invalid)?;
        qty = qty
            .checked_sub(c.quantity.ok_or(Error::Invalid)?.thousandths)
            .ok_or(Error::Invalid)?;
    }
    if qty < 0 || net < 0 {
        return Err(Error::Invalid);
    }
    let cost = saved
        .and_then(|s| s.amount)
        .map(|a| {
            i64::try_from((i128::from(a) * i128::from(qty) + 500) / 1000)
                .map_err(|_| Error::Invalid)
        })
        .transpose()?;
    Ok(Comparison {
        net,
        cost,
        profit: cost.map(|c| net - c),
        currency: currency.code().into(),
        remaining_thousandths: qty,
    })
}
