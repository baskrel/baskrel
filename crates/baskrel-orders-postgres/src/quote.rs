//! Snapshot commercial facts once. Replaying a sale never selects new prices or rates.
use crate::Error;
use baskrel_cart::{Applied, Kind, Quote, QuotedLine, SpendBasis, Totals};
use baskrel_pricing::Tier;
use baskrel_tax::{Assessment, Component, Rate, RoundAt, Status};
use baskrel_values::{ExactAmount, Money, Quantity};
use sqlx::{Postgres, Row, Transaction, postgres::PgRow};

type Tx<'a> = Transaction<'a, Postgres>;

// Older snapshots lack codes. Ignore only those missing labels, never change the saved quote.
pub(super) fn matches_replay<C: Copy + Eq, U: Copy + Eq>(
    saved: &Quote<C, U>,
    incoming: &Quote<C, U>,
) -> bool {
    if saved == incoming {
        return true;
    }
    let mut retry = incoming.clone();
    for (old, new) in saved.lines.iter().zip(&mut retry.lines) {
        for (a, b) in old
            .assessment
            .components
            .iter()
            .zip(&mut new.assessment.components)
        {
            if a.rate.code.is_none() {
                b.rate.code = None;
            }
        }
    }
    saved == &retry
}

fn status_name(status: Status) -> &'static str {
    match status {
        Status::Taxable => "taxable",
        Status::ZeroRated => "zero",
        Status::Exempt => "exempt",
        Status::CustomerExempt => "customer_exempt",
    }
}

fn index(n: usize) -> Result<i32, Error> {
    n.try_into().map_err(|_| Error::Invalid)
}

// Currency and unit tags are stored once. Check every place where the
// in-memory representation repeats one, before any write.
pub(crate) fn validate<C: Copy + Eq, U: Copy + Eq>(quote: &Quote<C, U>) -> Result<(), Error> {
    let t = quote.totals;
    let currency = t.gross.currency;
    let promotion_currency = match quote.promotion {
        Applied::None => currency,
        Applied::Tiered { spend, .. } => spend.currency,
        Applied::Fixed(amount) => amount.currency,
        Applied::PerLine { total, settled } => {
            if total.scaled() < 0 {
                return Err(Error::Invalid);
            }
            if let Some(amount) = settled
                && (amount.currency != currency
                    || amount.minor < 0
                    || ExactAmount::from(amount) != total)
            {
                return Err(Error::Invalid);
            }
            total.currency
        }
    };
    if promotion_currency != currency
        || [t.merchandise, t.shipping, t.fees, t.discount, t.net, t.tax]
            .iter()
            .any(|m| m.currency != currency)
    {
        return Err(Error::Invalid);
    }
    let mut net = 0i128;
    let mut tax = 0i128;
    let mut discount = 0i128;
    let mut reduction_scaled = 0i128;
    let mut merchandise = false;
    for line in &quote.lines {
        let price = match line.kind {
            Kind::Product {
                unit_price,
                quantity,
                ..
            }
            | Kind::Custom {
                unit_price,
                quantity,
                ..
            } => {
                if unit_price.unit != quantity.unit {
                    return Err(Error::Invalid);
                }
                merchandise = true;
                unit_price.price
            }
            Kind::Shipping(price) | Kind::Fee(price) => price,
        };
        let a = &line.assessment;
        if a.components.iter().any(|part| !part.rate.is_valid())
            || line.base.currency != currency
            || line.reduction.currency != currency
            || [price, line.discount, a.net, a.tax, a.gross]
                .iter()
                .any(|m| m.currency != currency)
        {
            return Err(Error::Invalid);
        }
        let components = a
            .components
            .iter()
            .try_fold(Money::from_minor(0, currency), |sum, c| {
                sum.checked_add(c.amount)
            })
            .map_err(|_| Error::Invalid)?;
        if components != a.tax || (a.status == Status::Taxable) == a.components.is_empty() {
            return Err(Error::Invalid);
        }
        net += i128::from(a.net.minor);
        tax += i128::from(a.tax.minor);
        discount += i128::from(line.discount.minor);
        if matches!(quote.promotion, Applied::PerLine { .. }) {
            if line.reduction.scaled() < 0 {
                return Err(Error::Invalid);
            }
            reduction_scaled = reduction_scaled
                .checked_add(line.reduction.scaled())
                .ok_or(Error::Invalid)?;
        }
    }
    if let Applied::PerLine { total, .. } = quote.promotion
        && reduction_scaled != total.scaled()
    {
        return Err(Error::Invalid);
    }
    if !merchandise
        || net != i128::from(t.net.minor)
        || tax != i128::from(t.tax.minor)
        || discount != i128::from(t.discount.minor)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

// Totals cannot detect the disappearance of a free item or a zero-cent rate.
fn component_count<C, U>(quote: &Quote<C, U>) -> Result<i32, Error> {
    index(
        quote
            .lines
            .iter()
            .map(|line| line.assessment.components.len())
            .sum(),
    )
}

pub async fn save<C: Copy + Eq, U: Copy + Eq + Into<i64>>(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    quote: &Quote<C, U>,
) -> Result<(), Error> {
    validate(quote)?;
    let t = quote.totals;
    let rounding = match quote.rounding {
        RoundAt::Line => "line",
        RoundAt::Subtotal => "subtotal",
    };
    let (coupon, minimum, points, basis, spend, per_line, per_line_settled) = match quote.promotion
    {
        Applied::None => (None, None, None, None, None, None, None),
        Applied::Fixed(amount) => (Some(amount.minor), None, None, None, None, None, None),
        Applied::Tiered { tier, basis, spend } => {
            let basis = match basis {
                SpendBasis::Eligible => "eligible",
                SpendBasis::Merchandise => "merchandise",
            };
            (
                None,
                Some(tier.minimum_minor),
                Some(i32::from(tier.basis_points)),
                Some(basis),
                Some(spend.scaled().to_string()),
                None,
                None,
            )
        }
        Applied::PerLine { total, settled } => (
            None,
            None,
            None,
            None,
            None,
            Some(total.scaled().to_string()),
            settled.map(|amount| amount.minor),
        ),
    };
    sqlx::query(
        "INSERT INTO baskrel_orders.quotes
        (order_id,revision,rounding,coupon,tier_minimum,basis_points,spend_basis,spend_scaled,
         per_line_scaled,per_line_settled,merchandise,discount,shipping,fees,net,tax,gross,line_count,component_count)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8::text::numeric,$9::text::numeric,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)",
    )
    .bind(order_id)
    .bind(revision)
    .bind(rounding)
    .bind(coupon)
    .bind(minimum)
    .bind(points)
    .bind(basis)
    .bind(spend)
    .bind(per_line)
    .bind(per_line_settled)
    .bind(t.merchandise.minor)
    .bind(t.discount.minor)
    .bind(t.shipping.minor)
    .bind(t.fees.minor)
    .bind(t.net.minor)
    .bind(t.tax.minor)
    .bind(t.gross.minor)
    .bind(index(quote.lines.len())?)
    .bind(component_count(quote)?)
    .execute(&mut **tx)
    .await?;
    for (pos, line) in quote.lines.iter().enumerate() {
        save_line(tx, order_id, revision, index(pos)?, line).await?;
    }
    Ok(())
}

async fn save_line<C: Copy, U: Copy + Into<i64>>(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    pos: i32,
    line: &QuotedLine<C, U>,
) -> Result<(), Error> {
    let (kind, price, unit, quantity, eligible, returnable) = match line.kind {
        Kind::Product {
            unit_price,
            quantity,
            eligible,
        } => (
            "product",
            unit_price.price,
            Some(quantity.unit.into()),
            Some(quantity.thousandths),
            Some(eligible),
            None,
        ),
        Kind::Custom {
            unit_price,
            quantity,
            discountable,
            returnable,
        } => (
            "custom",
            unit_price.price,
            Some(quantity.unit.into()),
            Some(quantity.thousandths),
            Some(discountable),
            Some(returnable),
        ),
        Kind::Shipping(price) => ("shipping", price, None, None, None, None),
        Kind::Fee(price) => ("fee", price, None, None, None, None),
    };
    let a = &line.assessment;
    sqlx::query("INSERT INTO baskrel_orders.quote_lines
        (order_id,revision,line_index,line_id,kind,price,unit,thousandths,eligible,returnable,
         base_scaled,reduction_scaled,discount,tax_status,net,tax,gross)
        VALUES ($1,$2,$3,$4::text::numeric,$5,$6,$7,$8,$9,$10,$11::text::numeric,$12::text::numeric,$13,$14,$15,$16,$17)")
        .bind(order_id).bind(revision).bind(pos).bind(line.id.to_string())
        .bind(kind).bind(price.minor).bind(unit).bind(quantity).bind(eligible).bind(returnable)
        .bind(line.base.scaled().to_string()).bind(line.reduction.scaled().to_string()).bind(line.discount.minor)
        .bind(status_name(a.status)).bind(a.net.minor).bind(a.tax.minor).bind(a.gross.minor)
        .execute(&mut **tx).await?;
    for (i, c) in a.components.iter().enumerate() {
        let ppm = i32::try_from(c.rate.ppm).map_err(|_| Error::Invalid)?;
        sqlx::query(
            "INSERT INTO baskrel_orders.quote_components
            (order_id,revision,line_index,component_index,rate_id,ppm,compound,amount,rate_code)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
        )
        .bind(order_id)
        .bind(revision)
        .bind(pos)
        .bind(index(i)?)
        .bind(c.rate.revision_id)
        .bind(ppm)
        .bind(c.rate.compound)
        .bind(c.amount.minor)
        .bind(&c.rate.code)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

fn money<C: Eq>(row: &PgRow, column: &str, currency: C) -> Result<Money<C>, Error> {
    Ok(Money::from_minor(row.try_get(column)?, currency))
}
fn exact<C>(row: &PgRow, column: &str, currency: C) -> Result<ExactAmount<C>, Error> {
    let value = row
        .try_get::<&str, _>(column)?
        .parse()
        .map_err(|_| Error::Invalid)?;
    ExactAmount::from_scaled(value, currency).map_err(|_| Error::Invalid)
}

fn promotion<C: Copy + Eq>(row: &PgRow, currency: C) -> Result<Applied<C>, Error> {
    if let Some(minimum) = row.try_get::<Option<i64>, _>("tier_minimum")? {
        let points = row
            .try_get::<i32, _>("basis_points")?
            .try_into()
            .map_err(|_| Error::Invalid)?;
        let basis = match row.try_get::<&str, _>("spend_basis")? {
            "eligible" => SpendBasis::Eligible,
            "merchandise" => SpendBasis::Merchandise,
            _ => return Err(Error::Invalid),
        };
        Ok(Applied::Tiered {
            tier: Tier::new(minimum, points),
            basis,
            spend: exact(row, "spend_scaled", currency)?,
        })
    } else if let Some(coupon) = row.try_get::<Option<i64>, _>("coupon")? {
        Ok(Applied::Fixed(Money::from_minor(coupon, currency)))
    } else if let Some(per_line) = row.try_get::<Option<&str>, _>("per_line_scaled")? {
        let value = per_line.parse().map_err(|_| Error::Invalid)?;
        let total = ExactAmount::from_scaled(value, currency).map_err(|_| Error::Invalid)?;
        let settled = row
            .try_get::<Option<i64>, _>("per_line_settled")?
            .map(|minor| Money::from_minor(minor, currency));
        Ok(Applied::PerLine { total, settled })
    } else if row.try_get::<Option<i64>, _>("per_line_settled")?.is_some() {
        Err(Error::Invalid)
    } else {
        Ok(Applied::None)
    }
}

fn decode_line<C: Copy + Eq, U: Copy + Eq + From<i64>>(
    row: &PgRow,
    currency: C,
) -> Result<QuotedLine<C, U>, Error> {
    let price = money(row, "price", currency)?;
    let kind = match row.try_get::<&str, _>("kind")? {
        "shipping" => Kind::Shipping(price),
        "fee" => Kind::Fee(price),
        "product" => {
            let unit = U::from(row.try_get::<i64, _>("unit")?);
            Kind::Product {
                unit_price: price.per(unit),
                quantity: Quantity::from_thousandths(row.try_get("thousandths")?, unit),
                eligible: row.try_get("eligible")?,
            }
        }
        "custom" => {
            let unit = U::from(row.try_get::<i64, _>("unit")?);
            Kind::Custom {
                unit_price: price.per(unit),
                quantity: Quantity::from_thousandths(row.try_get("thousandths")?, unit),
                discountable: row.try_get("eligible")?,
                returnable: row.try_get("returnable")?,
            }
        }
        _ => return Err(Error::Invalid),
    };
    let status = match row.try_get::<&str, _>("tax_status")? {
        "taxable" => Status::Taxable,
        "zero" => Status::ZeroRated,
        "customer_exempt" => Status::CustomerExempt,
        "exempt" => Status::Exempt,
        _ => return Err(Error::Invalid),
    };
    Ok(QuotedLine {
        id: row
            .try_get::<&str, _>("line_id")?
            .parse()
            .map_err(|_| Error::Invalid)?,
        kind,
        base: exact(row, "base_scaled", currency)?,
        reduction: exact(row, "reduction_scaled", currency)?,
        discount: money(row, "discount", currency)?,
        assessment: Assessment {
            status,
            net: money(row, "net", currency)?,
            tax: money(row, "tax", currency)?,
            gross: money(row, "gross", currency)?,
            components: vec![],
        },
    })
}

async fn lines<C: Copy + Eq, U: Copy + Eq + From<i64>>(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    currency: C,
) -> Result<Vec<QuotedLine<C, U>>, Error> {
    let rows = sqlx::query(
        "SELECT line_index,line_id::text,kind,price,unit,thousandths,eligible,returnable,
        base_scaled::text,reduction_scaled::text,discount,tax_status,net,tax,gross
        FROM baskrel_orders.quote_lines WHERE order_id=$1 AND revision=$2 ORDER BY line_index",
    )
    .bind(order_id)
    .bind(revision)
    .fetch_all(&mut **tx)
    .await?;
    let mut lines = Vec::with_capacity(rows.len());
    for row in rows {
        if row.try_get::<i32, _>("line_index")? != index(lines.len())? {
            return Err(Error::Invalid);
        }
        lines.push(decode_line(&row, currency)?);
    }
    let rates = sqlx::query(
        "SELECT line_index,rate_id,ppm,compound,amount,rate_code FROM baskrel_orders.quote_components
        WHERE order_id=$1 AND revision=$2 ORDER BY line_index,component_index",
    )
    .bind(order_id)
    .bind(revision)
    .fetch_all(&mut **tx)
    .await?;
    for row in rates {
        let pos = row.try_get::<i32, _>("line_index")? as usize;
        let line = lines.get_mut(pos).ok_or(Error::Invalid)?;
        let rate = Rate {
            revision_id: row.try_get("rate_id")?,
            code: row.try_get("rate_code")?,
            ppm: row
                .try_get::<i32, _>("ppm")?
                .try_into()
                .map_err(|_| Error::Invalid)?,
            compound: row.try_get("compound")?,
        };
        line.assessment.components.push(Component {
            rate,
            amount: money(&row, "amount", currency)?,
        });
    }
    Ok(lines)
}

/// Load with the currency identity verified against the owning order header.
pub async fn load<C: Copy + Eq, U: Copy + Eq + From<i64>>(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    currency: C,
) -> Result<Quote<C, U>, Error> {
    let row = sqlx::query(
        "SELECT line_count,component_count,rounding,coupon,tier_minimum,basis_points,spend_basis,spend_scaled::text,
        per_line_scaled::text AS per_line_scaled,per_line_settled,merchandise,discount,shipping,fees,net,tax,gross
        FROM baskrel_orders.quotes WHERE order_id=$1 AND revision=$2",
    )
    .bind(order_id)
    .bind(revision)
    .fetch_one(&mut **tx)
    .await?;
    let rounding = match row.try_get::<&str, _>("rounding")? {
        "line" => RoundAt::Line,
        "subtotal" => RoundAt::Subtotal,
        _ => return Err(Error::Invalid),
    };
    let amount = |name: &str| money(&row, name, currency);
    let quote = Quote {
        rounding,
        promotion: promotion(&row, currency)?,
        totals: Totals {
            merchandise: amount("merchandise")?,
            discount: amount("discount")?,
            shipping: amount("shipping")?,
            fees: amount("fees")?,
            net: amount("net")?,
            tax: amount("tax")?,
            gross: amount("gross")?,
        },
        lines: lines(tx, order_id, revision, currency).await?,
    };
    if index(quote.lines.len())? != row.try_get::<i32, _>("line_count")?
        || component_count(&quote)? != row.try_get::<i32, _>("component_count")?
    {
        return Err(Error::Invalid);
    }
    validate(&quote)?;
    Ok(quote)
}
