use baskrel_search::{
    SortOrder,
    catalogue::{CatalogueHit, CatalogueQuery, CatalogueResult, Mode},
};
use sqlx::{Postgres, QueryBuilder, Row, types::Json};

use super::{
    Error, Tx, currency_to_string, decode_search_result, order_by_sql, parse_positive_u64,
    projection::LIVE_BUILD,
};

pub(super) async fn search(tx: &mut Tx<'_>, q: &CatalogueQuery) -> Result<CatalogueResult, Error> {
    let mut sql = QueryBuilder::<Postgres>::new("WITH scope AS NOT MATERIALIZED (SELECT ");
    sql.push_bind(q.context.store as i64)
        .push("::bigint AS store, ")
        .push_bind(&q.context.channel)
        .push("::text AS channel, ")
        .push_bind(currency_to_string(q.context.currency))
        .push("::text AS currency, ")
        .push_bind(LIVE_BUILD)
        .push("::bigint AS build), ");
    sql.push(
        "products AS NOT MATERIALIZED (
            SELECT p.* FROM baskrel_search.products p JOIN scope USING (store,channel,currency,build)
         ), offers AS NOT MATERIALIZED (
            SELECT o.* FROM baskrel_search.offers o JOIN scope USING (store,channel,currency,build)
         ), groups AS NOT MATERIALIZED (
            SELECT g.* FROM baskrel_search.offer_groups g JOIN scope USING (store,channel,currency,build)
         ), filters AS NOT MATERIALIZED (SELECT ",
    );
    let facets = &q.query.facets;
    sql.push_bind(facets.categories.iter().collect::<Vec<_>>())
        .push("::text[] AS categories, ")
        .push_bind(facets.tags.iter().collect::<Vec<_>>())
        .push("::text[] AS tags, ")
        .push_bind(Json(&facets.attributes))
        .push("::jsonb AS attributes), matched AS MATERIALIZED (SELECT ");
    sql.push(match q.mode {
        Mode::Product => "o.product",
        Mode::Variant => "o.variant",
    });
    sql.push(
        " AS doc_id, o.product, o.variant, g.ordinal, o.price_cents, o.availability,
                o.updated_at_ms, 0.0::float8 AS score
         FROM offers o JOIN products p USING (product)
         JOIN groups g USING (product,variant)
         CROSS JOIN filters f
         WHERE (cardinality(f.categories)=0 OR p.categories && f.categories)
           AND (cardinality(f.tags)=0 OR p.tags && f.tags)",
    );
    if !facets.availability.is_empty() {
        sql.push(" AND o.availability = ANY(")
            .push_bind(
                facets
                    .availability
                    .iter()
                    .map(|a| a.as_str())
                    .collect::<Vec<_>>(),
            )
            .push("::text[])");
    }
    if facets.currency.is_some() {
        sql.push(" AND o.price_cents IS NOT NULL");
    }
    if let Some(min) = facets.min_price_cents {
        sql.push(" AND o.price_cents >= ").push_bind(min);
    }
    if let Some(max) = facets.max_price_cents {
        sql.push(" AND o.price_cents <= ").push_bind(max);
    }
    for (key, allowed) in &facets.attributes {
        sql.push(" AND ((o.attributes || g.attributes) -> ")
            .push_bind(key)
            .push("::text) ?| ")
            .push_bind(allowed.iter().collect::<Vec<_>>())
            .push("::text[]");
    }
    push_page(&mut sql, q);
    push_buckets(&mut sql);
    let rows = sql.build().fetch_all(&mut **tx).await?;
    let (hits, total, facets) = decode_search_result(rows, |row, hit| {
        Ok(CatalogueHit {
            product: parse_positive_u64(row.try_get("product")?)?,
            variant: parse_positive_u64(row.try_get("variant")?)?,
            hit,
        })
    })?;
    Ok(CatalogueResult {
        hits,
        total,
        facets,
    })
}

fn push_page(sql: &mut QueryBuilder<Postgres>, q: &CatalogueQuery) {
    let order = match q.query.sort {
        SortOrder::Relevance => "score DESC, doc_id ASC",
        SortOrder::TitleAsc => "p.title ASC, doc_id ASC",
        sort => order_by_sql(sort),
    };
    sql.push(
        "), cards AS MATERIALIZED (
            SELECT DISTINCT ON (doc_id) doc_id, product, variant, price_cents, availability,
                max(updated_at_ms) OVER result AS updated_at_ms, max(score) OVER result AS score
            FROM matched
            WINDOW result AS (PARTITION BY doc_id)
            ORDER BY doc_id, CASE availability WHEN 'in_stock' THEN 1 WHEN 'backorder' THEN 2 ELSE 3 END,
                     price_cents NULLS LAST, variant
         ), page AS (
            SELECT c.*, row_number() OVER (ORDER BY ",
    );
    sql.push(order).push(") AS sort_pos FROM cards c");
    if q.query.sort == SortOrder::TitleAsc {
        sql.push(" JOIN products p USING (product)");
    }
    sql.push(" ORDER BY ")
        .push(order)
        .push(" LIMIT ")
        .push_bind(i64::from(q.query.limit))
        .push(" OFFSET ")
        .push_bind(i64::from(q.query.offset))
        .push(
            ")
            SELECT 'hit' AS row_kind, m.doc_id, m.product, m.variant, o.sku, ",
        );
    sql.push(match q.mode {
        Mode::Product => "p.title",
        Mode::Variant => "o.title",
    });
    sql.push(
        " AS title, 'public' AS visibility, m.availability, m.price_cents,
             CASE WHEN m.price_cents IS NOT NULL THEN o.currency END AS currency,
             m.score, m.updated_at_ms, m.sort_pos,
             NULL::text AS facet_key, NULL::text AS facet_value, NULL::bigint AS facet_count
         FROM page m JOIN offers o USING (product,variant) JOIN products p USING (product)
         UNION ALL
         SELECT 'total', NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,count(*)
         FROM cards",
    );
}

fn push_buckets(sql: &mut QueryBuilder<Postgres>) {
    sql.push(
        " UNION ALL
         SELECT b.kind, NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,
                b.key, b.value, count(DISTINCT m.doc_id)
         FROM matched m
         JOIN offers o USING (product,variant)
         JOIN products p USING (product)
         JOIN groups g USING (product,variant,ordinal)
         CROSS JOIN filters f
         CROSS JOIN LATERAL (
            SELECT 'availability', NULL::text, m.availability
            UNION ALL
            SELECT 'category', NULL, v FROM unnest(p.categories) v
            WHERE cardinality(f.categories)=0 OR v=ANY(f.categories)
            UNION ALL
            SELECT 'tag', NULL, v FROM unnest(p.tags) v
            WHERE cardinality(f.tags)=0 OR v=ANY(f.tags)
            UNION ALL
            SELECT 'attribute', a.key, v FROM jsonb_each(o.attributes || g.attributes) a
            CROSS JOIN LATERAL jsonb_array_elements_text(a.value) v
            WHERE NOT (f.attributes ? a.key) OR (f.attributes -> a.key) ? v
         ) b(kind,key,value)
         GROUP BY b.kind, b.key, b.value",
    );
}
