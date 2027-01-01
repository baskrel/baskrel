use super::{BuyerContext, BuyerOrder, Error, Tx, project, summary};
use sqlx::{FromRow, Row};

/// All supplied filters must match within one purchase context.
#[derive(Clone, PartialEq, Eq)]
pub struct BuyerQuery {
    /// Literal substring of the order number or a recorded merchandise name.
    pub search: Option<String>,
    pub channel: Option<String>,
    pub status: Option<summary::OrderStatus>,
    /// Inclusive acceptance time.
    pub accepted_from_ms: Option<i64>,
    /// Exclusive acceptance time.
    pub accepted_to_ms: Option<i64>,
    /// 1–200, default 50.
    pub limit: u32,
}

impl Default for BuyerQuery {
    fn default() -> Self {
        Self {
            search: None,
            channel: None,
            status: None,
            accepted_from_ms: None,
            accepted_to_ms: None,
            limit: 50,
        }
    }
}

/// Keep this continuation on the server. It does not confer access.
#[derive(Clone)]
pub struct BuyerCursor {
    session: BuyerContext,
    customer: i64,
    query: BuyerQuery,
    accepted_ms: i64,
    order_id: i64,
}

pub struct BuyerPage {
    /// All visible matches at this read, including those before the cursor.
    pub total: i64,
    pub items: Vec<BuyerOrder>,
    pub next_cursor: Option<BuyerCursor>,
}

/// Recheck standing and return the selected purchases newest first, breaking
/// acceptance-time ties by descending order ID. Start a fresh transaction
/// for each page and commit before releasing any results.
pub async fn list_buyer_orders(
    tx: &mut Tx<'_>,
    session: impl Into<BuyerContext>,
    query: &BuyerQuery,
    after: Option<&BuyerCursor>,
) -> Result<BuyerPage, Error> {
    let session = session.into();
    let (customer, company, member) = session.authorize(tx).await?;
    if !(1..=200).contains(&query.limit)
        || after
            .is_some_and(|c| c.session != session || c.customer != customer || &c.query != query)
    {
        return Err(Error::Invalid);
    }
    if let Some(search) = &query.search {
        summary::validate_text(search, 256)?;
    }
    if let Some(channel) = &query.channel {
        summary::validate_text(channel, summary::MAX_CHANNEL_BYTES)?;
    }
    let from = query.accepted_from_ms.unwrap_or(0);
    if from < 0 || query.accepted_to_ms.is_some_and(|to| to <= from) {
        return Err(Error::Invalid);
    }
    // Count and page share one statement snapshot, even on an empty continuation.
    let rows = sqlx::query(
        "WITH matches AS (
         SELECT o.order_id,o.accepted_ms FROM baskrel_orders.orders o
         JOIN baskrel_orders.purchase_buyers b USING (order_id)
         WHERE o.store_id=$1 AND b.company_id IS NOT DISTINCT FROM $11
         AND (($13 AND b.company_id IS NOT NULL)
              OR (b.customer_id=$2 AND b.membership_id IS NOT DISTINCT FROM $12))
         AND ($3::text IS NULL OR o.channel=$3)
         AND ($4::text IS NULL OR o.status=$4)
         AND o.accepted_ms >= $5 AND ($6::bigint IS NULL OR o.accepted_ms < $6)
         AND ($7::text IS NULL OR strpos(lower(o.order_number),lower($7)) > 0
              OR EXISTS (SELECT FROM baskrel_orders.purchase_labels l
                         WHERE l.order_id=o.order_id AND strpos(lower(l.name),lower($7)) > 0))
         ), page AS (
           SELECT order_id FROM matches
           WHERE $8::bigint IS NULL OR (accepted_ms,order_id) < ($8,$9)
           ORDER BY accepted_ms DESC, order_id DESC LIMIT $10
         )
         SELECT counts.total,o.* FROM (SELECT count(*) AS total FROM matches) counts
         LEFT JOIN page ON true
         LEFT JOIN baskrel_orders.orders o ON o.order_id=page.order_id
         ORDER BY o.accepted_ms DESC,o.order_id DESC",
    )
    .bind(summary::validate_positive_u64(session.session.store)?)
    .bind(customer)
    .bind(&query.channel)
    .bind(query.status.map(summary::OrderStatus::as_str))
    .bind(from)
    .bind(query.accepted_to_ms)
    .bind(&query.search)
    .bind(after.map(|c| c.accepted_ms))
    .bind(after.map(|c| c.order_id))
    .bind(i64::from(query.limit) + 1)
    .bind(company)
    .bind(member)
    .bind(session.company_wide)
    .fetch_all(&mut **tx)
    .await?;
    let total = rows[0].try_get("total")?;
    let mut items = Vec::new();
    for row in rows.iter().take(query.limit as usize) {
        if row.try_get::<Option<i64>, _>("order_id")?.is_some() {
            items.push(project(
                summary::OrderHeaderRow::from_row(row)?.into_summary()?,
            ));
        }
    }
    let next_cursor = if rows.len() > query.limit as usize {
        items.last().map(|last| BuyerCursor {
            session,
            customer,
            query: query.clone(),
            accepted_ms: last.accepted_ms,
            order_id: last.order_id,
        })
    } else {
        None
    };
    Ok(BuyerPage {
        total,
        items,
        next_cursor,
    })
}
