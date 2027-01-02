//! Settled tax by historical rate and quote jurisdiction.
use crate::{Currency, Error, Tx, revenue};
use baskrel_cart::Kind;
use baskrel_orders::Action;
use baskrel_reports::metrics;
use baskrel_tax::Component;
use std::collections::BTreeMap;

/// Attach a trusted, non-personal jurisdiction key in the transaction introducing
/// the quote. A later retry can verify, but never fill in or replace, evidence.
pub async fn record(
    tx: &mut Tx<'_>,
    store: u64,
    order: i64,
    revision: i64,
    place: &str,
) -> Result<(), Error> {
    let store = crate::summary::validate_positive_u64(store)?;
    if !(1..=64).contains(&place.len())
        || !place
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
    {
        return Err(Error::Invalid);
    }
    let result = sqlx::query(
        "INSERT INTO baskrel_orders.tax_places
        SELECT q.order_id,q.revision,$4 FROM baskrel_orders.quotes q
        JOIN baskrel_orders.orders o USING(order_id)
        WHERE o.store_id=$1 AND q.order_id=$2 AND q.revision=$3
        AND q.introduced_in=pg_current_xact_id() ON CONFLICT DO NOTHING",
    )
    .bind(store)
    .bind(order)
    .bind(revision)
    .bind(place)
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() == 0 {
        let saved: Option<String> = sqlx::query_scalar(
            "SELECT p.place FROM baskrel_orders.tax_places p
            JOIN baskrel_orders.orders o USING(order_id)
            WHERE o.store_id=$1 AND p.order_id=$2 AND p.revision=$3",
        )
        .bind(store)
        .bind(order)
        .bind(revision)
        .fetch_optional(&mut **tx)
        .await?;
        if saved.as_deref() != Some(place) {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

/// Minor units. Credits are positive reductions. Missing code or place is unknown.
#[derive(Default, Debug)]
pub struct Row {
    pub ppm: u32,
    pub compound: bool,
    pub code: Option<String>,
    pub place: Option<String>,
    pub goods: i64,
    pub shipping: i64,
    pub fees: i64,
    pub goods_credit: i64,
    pub shipping_credit: i64,
    pub fee_credit: i64,
    pub net: i64,
}

type Groups = BTreeMap<(u32, bool, Option<String>, Option<String>), Row>;

fn book<C>(
    groups: &mut Groups,
    kind: Kind<C, i64>,
    place: Option<&String>,
    parts: &[Component<C>],
    credit: bool,
) -> Result<i128, Error> {
    let mut sum = 0i128;
    for part in parts {
        let rate = &part.rate;
        let key = (rate.ppm, rate.compound, rate.code.clone(), place.cloned());
        let row = groups
            .entry(key)
            .or_insert_with_key(|(ppm, compound, code, place)| Row {
                ppm: *ppm,
                compound: *compound,
                code: code.clone(),
                place: place.clone(),
                ..Default::default()
            });
        let field = match (&kind, credit) {
            (Kind::Shipping(_), false) => &mut row.shipping,
            (Kind::Shipping(_), true) => &mut row.shipping_credit,
            (Kind::Fee(_), false) => &mut row.fees,
            (Kind::Fee(_), true) => &mut row.fee_credit,
            (_, false) => &mut row.goods,
            (_, true) => &mut row.goods_credit,
        };
        let amount = part.amount.minor;
        let reduction = if credit {
            amount.checked_neg().ok_or(Error::Invalid)?
        } else {
            amount
        };
        if reduction < 0 {
            return Err(Error::Invalid);
        }
        *field = field.checked_add(reduction).ok_or(Error::Invalid)?;
        sum += i128::from(amount);
    }
    Ok(sum)
}

/// Additional grants beyond `metrics::REQUIRED` and `channel`.
pub const REQUIRED: &[&str] = &[
    "tax_detail",
    "ppm",
    "compound",
    "code",
    "place",
    "goods",
    "goods_credit",
    "shipping_credit",
    "fee_credit",
    "net",
];

/// Read one authorized store snapshot, using revenue's currency and date rules.
pub async fn read<C: Currency>(
    db: &mut sqlx::PgConnection,
    currency: C,
    q: &revenue::Query,
    allow: impl Fn(u64, Option<u64>, &str) -> bool,
) -> Result<Vec<Row>, Error> {
    let (mut tx, store, ids) = revenue::begin(db, currency, q, &allow, REQUIRED).await?;
    let mut groups = Groups::new();
    for id in ids {
        let order = revenue::load_snapshot(&mut tx, store, id, currency).await?;
        let history = revenue::history(q.store, id as u64, &order)?;
        let (report, sale) = metrics::reconcile_with_sale(
            q.store,
            currency.code(),
            &history,
            q.period.clone(),
            q.basis,
            q.view,
            |s, i, k| allow(s, Some(i), k),
        )
        .map_err(|e| match e {
            metrics::Error::Denied => Error::Unauthorized,
            _ => Error::Invalid,
        })?;
        let Some(at) = sale else { continue };
        let places: BTreeMap<i64, String> = sqlx::query_as(
            "SELECT revision,place FROM baskrel_orders.tax_places WHERE order_id=$1",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect();
        let mut origins = BTreeMap::new();
        let mut total = 0i128;
        // Keep the introducing quote even when its charge lies outside this period.
        let quotes = std::iter::once((0, at, order.original())).chain(
            order.history().iter().enumerate().filter_map(|(i, r)| {
                if let Action::Add { quote, .. } = &r.action {
                    Some((
                        i as i64 + 1,
                        q.view.adjustment_dates(at, r.stamp.at_ms).0,
                        quote.as_ref(),
                    ))
                } else {
                    None
                }
            }),
        );
        for (revision, date, quote) in quotes {
            let place = places.get(&revision);
            for line in &quote.lines {
                origins.insert(line.id, place);
                if q.period.contains(&date) {
                    total += book(
                        &mut groups,
                        line.kind,
                        place,
                        &line.assessment.components,
                        false,
                    )?;
                }
            }
        }
        for r in order.history() {
            if q.period
                .contains(&q.view.adjustment_dates(at, r.stamp.at_ms).1)
            {
                for c in &r.credits {
                    let place = *origins.get(&c.line_id).ok_or(Error::Invalid)?;
                    total += book(
                        &mut groups,
                        order.line_kind(c.line_id)?,
                        place,
                        &c.amount.components,
                        true,
                    )?;
                }
            }
        }
        if total != i128::from(report.tax) {
            return Err(Error::Invalid);
        }
    }
    tx.commit().await?;
    groups
        .into_values()
        .map(|mut r| {
            r.net = (i128::from(r.goods) + i128::from(r.shipping) + i128::from(r.fees)
                - i128::from(r.goods_credit)
                - i128::from(r.shipping_credit)
                - i128::from(r.fee_credit))
            .try_into()
            .map_err(|_| Error::Invalid)?;
            Ok(r)
        })
        .collect()
}
