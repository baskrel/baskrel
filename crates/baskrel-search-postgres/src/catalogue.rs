use baskrel_search::{
    SortOrder,
    catalogue::{CatalogueHit, CatalogueQuery, CatalogueResult, Mode, TextScope},
    query_tokens, trigrams,
};
use sqlx::{Postgres, QueryBuilder, Row, types::Json};

use super::{
    Error, ExtensionConfig, Tx, currency_to_string, decode_search_result, jaccard_overlap_sql,
    order_by_sql, parse_positive_u64, projection::REPRESENTATIVE_ORDER, regconfig_sql,
    upsert_vector_sql,
};

pub(super) async fn search(
    tx: &mut Tx<'_>,
    q: &CatalogueQuery,
    ext: &ExtensionConfig,
    summary: bool,
) -> Result<CatalogueResult, Error> {
    let mut sql = statement(QueryBuilder::new(""), q, ext, summary)?;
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

pub(super) fn statement(
    mut sql: QueryBuilder<Postgres>,
    q: &CatalogueQuery,
    ext: &ExtensionConfig,
    summary: bool,
) -> Result<QueryBuilder<Postgres>, Error> {
    sql.push("WITH scope AS NOT MATERIALIZED (SELECT ");
    sql.push_bind(q.context.store as i64)
        .push("::bigint AS store, ")
        .push_bind(&q.context.channel)
        .push("::text AS channel, ")
        .push_bind(currency_to_string(q.context.currency))
        .push(
            "::text AS currency, coalesce((SELECT live FROM baskrel_search.search_builds
             WHERE (store,channel,currency)=($1,$2,$3)),1) AS build), ",
        );
    sql.push(
        "products AS NOT MATERIALIZED (
            SELECT p.* FROM baskrel_search.products p JOIN scope USING (store,channel,currency,build)
            WHERE NOT EXISTS (
                SELECT 1 FROM baskrel_search.refresh_work w
                WHERE w.withdrawal AND (w.store,w.channel,w.currency,w.product)
                                      =(p.store,p.channel,p.currency,p.product)
            )
         ), ",
    );
    if !summary {
        sql.push("offers AS NOT MATERIALIZED (
            SELECT o.* FROM baskrel_search.offers o JOIN scope USING (store,channel,currency,build)
         ), groups AS NOT MATERIALIZED (
            SELECT g.* FROM baskrel_search.offer_groups g JOIN scope USING (store,channel,currency,build)
         ), ");
    }
    sql.push("filters AS NOT MATERIALIZED (SELECT ");
    let facets = &q.query.facets;
    sql.push_bind(facets.categories.iter().collect::<Vec<_>>())
        .push("::text[] AS categories, ")
        .push_bind(facets.tags.iter().collect::<Vec<_>>())
        .push("::text[] AS tags, ")
        .push_bind(Json(&facets.attributes))
        .push("::jsonb AS attributes), ");
    push_choice_text(&mut sql, q, ext, summary)?;
    push_page(&mut sql, q, summary);
    push_buckets(&mut sql, summary);
    Ok(sql)
}

fn push_candidates(
    sql: &mut QueryBuilder<Postgres>,
    q: &CatalogueQuery,
    summary: bool,
    fields: &'static str,
) {
    let facets = &q.query.facets;
    sql.push("candidates AS NOT MATERIALIZED (SELECT p.categories, p.tags, ");
    if summary {
        sql.push(
            "p.product AS doc_id, p.product, p.representative_variant AS variant,
                p.price_cents, p.availability, p.updated_at_ms, p.availability_buckets, p.attributes, ",
        )
        .push(fields)
        .push(" FROM products p");
    } else {
        sql.push(match q.mode {
            Mode::Product => "o.product",
            Mode::Variant => "o.variant",
        });
        sql.push(
            " AS doc_id, o.product, o.variant, o.price_cents, o.availability,
                o.updated_at_ms, ARRAY[o.availability] AS availability_buckets,
                o.attributes || g.attributes AS attributes, ",
        )
        .push(fields)
        .push(
            " FROM offers o JOIN products p USING (product)
                JOIN groups g USING (product,variant)",
        );
    }
    sql.push(" CROSS JOIN filters f CROSS JOIN params t WHERE TRUE");
    if !facets.categories.is_empty() {
        sql.push(" AND p.categories && f.categories");
    }
    if !facets.tags.is_empty() {
        sql.push(" AND p.tags && f.tags");
    }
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
    if !facets.attributes.is_empty() && facets.attributes.values().all(|values| values.len() == 1) {
        // The GIN candidate may span groups. A group replaces every choice key at once.
        sql.push(
            " AND o.attributes @> f.attributes AND (o.attributes || g.attributes) @> f.attributes",
        );
        return;
    }
    for (key, allowed) in &facets.attributes {
        sql.push(" AND ((o.attributes || g.attributes) -> ")
            .push_bind(key)
            .push("::text) ?| ")
            .push_bind(allowed.iter().collect::<Vec<_>>())
            .push("::text[]");
    }
}

fn push_choice_text(
    sql: &mut QueryBuilder<Postgres>,
    q: &CatalogueQuery,
    ext: &ExtensionConfig,
    summary: bool,
) -> Result<(), Error> {
    let raw = q.query.text.as_deref().unwrap_or_default();
    let tokens = query_tokens(raw)?;
    if tokens.is_empty() {
        sql.push("params AS (SELECT 1), ");
        push_candidates(sql, q, summary, "0.0::float8 AS score");
        sql.push("), matched AS MATERIALIZED (SELECT * FROM candidates");
        if !raw.trim().is_empty() {
            sql.push(" WHERE FALSE");
        }
        return Ok(());
    }
    let config = regconfig_sql(&q.query.dictionary)?;
    let schema = ext.validated_schema()?;
    let fuzzy = q.query.fuzzy_threshold;
    sql.push(format!(
        "params AS (SELECT pg_catalog.to_tsquery({config}, "
    ))
    .push_bind(tokens.join(" & "))
    .push(") AS tsq, ")
    .push_bind(&tokens)
    .push("::text[] AS tokens");
    if let Some(threshold) = fuzzy {
        let normalized = tokens.join(" ");
        sql.push(", ")
            .push_bind(threshold)
            .push("::float8 AS threshold, ")
            .push_bind(trigrams(&normalized).into_iter().collect::<Vec<_>>())
            .push("::text[] AS q_tri, ")
            .push_bind(&normalized)
            .push("::text AS norm_q");
    }
    sql.push("), ");
    let shared = q.text_scope == TextScope::Shared;
    if shared {
        push_candidates(
            sql,
            q,
            summary,
            "p.search_vector, p.normalized_text, p.trigrams",
        );
        sql.push(" AND (p.search_vector @@ t.tsq");
        if fuzzy.is_some() {
            sql.push(" OR p.trigrams && t.q_tri");
        }
    } else {
        sql.push(format!(
            "terms AS MATERIALIZED (
            SELECT 1 << (i::int-1) AS bit, pg_catalog.to_tsquery({config}, token) AS term
            FROM params, unnest(tokens) WITH ORDINALITY AS query(token,i)
        ), "
        ));
        push_candidates(
            sql,
            q,
            summary,
            "o.ordinary_vector, o.ordinary_text, o.choice_text,
            g.attributes AS choices, f.attributes AS selected,
            (CASE WHEN p.dictionary IN ('simple','english','french','spanish','german')
                  THEN 'pg_catalog.' || p.dictionary ELSE pg_catalog.quote_ident(p.dictionary)
             END)::pg_catalog.regconfig AS dictionary",
        );
        sql.push(" AND (o.search_vector @@ t.tsq");
        if fuzzy.is_some() {
            sql.push(" OR o.trigrams && t.q_tri");
        }
    }
    sql.push(
        ")), verified AS (SELECT c.doc_id, c.product, c.variant, c.categories, c.tags, c.availability_buckets, c.price_cents,
        c.availability, c.updated_at_ms, ",
    );
    if shared {
        sql.push(
            "c.attributes, c.search_vector @@ t.tsq AS exact,
            c.search_vector, c.normalized_text,
            ARRAY(SELECT x FROM unnest(c.trigrams) x ORDER BY x COLLATE \"C\" LIMIT 512) AS trigrams
            FROM candidates c CROSS JOIN params t",
        );
    } else {
        push_compatible_values(sql, schema, fuzzy.is_some());
    }
    push_scores(sql, schema, fuzzy.is_some(), shared);
    Ok(())
}

fn push_scores(sql: &mut QueryBuilder<Postgres>, schema: Option<&str>, fuzzy: bool, shared: bool) {
    sql.push("), scored AS (SELECT d.doc_id, d.product, d.variant, d.categories, d.tags,
        d.availability_buckets, d.price_cents, d.availability, d.updated_at_ms, d.attributes, d.exact,
        CASE WHEN d.exact THEN pg_catalog.ts_rank_cd(d.search_vector, p.tsq)::float8 ELSE 0 END AS rank");
    if !fuzzy {
        sql.push(
            " FROM verified d CROSS JOIN params p),
            matched AS MATERIALIZED (SELECT *, rank AS score FROM scored WHERE exact",
        );
        return;
    }
    // A fuzzy-only group cannot broaden the buckets of an exact variant.
    if !shared {
        sql.push(", bool_or(d.exact) OVER (PARTITION BY d.variant) AS has_exact");
    }
    sql.push(", GREATEST(").push(jaccard_overlap_sql());
    if let Some(schema) = schema {
        sql.push(format!(
            r#", "{schema}".similarity(d.normalized_text, p.norm_q)::float8"#
        ));
    }
    sql.push(
        ") AS similarity, p.threshold FROM verified d CROSS JOIN params p),
        matched AS MATERIALIZED (SELECT *, rank+similarity AS score FROM scored WHERE exact OR (",
    );
    if !shared {
        sql.push("NOT has_exact AND ");
    }
    sql.push("similarity >= threshold)");
}

fn push_compatible_values(sql: &mut QueryBuilder<Postgres>, schema: Option<&str>, fuzzy: bool) {
    let value = if schema.is_some() {
        "v.raw"
    } else {
        "c.choice_text ->> v.raw"
    };
    let vector = upsert_vector_sql("c.dictionary", schema, value);
    let eligible = upsert_vector_sql("c.dictionary", schema, "e.content");
    sql.push(format!(
        "c.attributes || coalesce(e.eligible,'{{}}') AS attributes, e.exact, c.ordinary_vector || {eligible} AS search_vector"
    ));
    if fuzzy {
        sql.push(
            ", content.normalized_text,
            ARRAY(SELECT DISTINCT substr('  ' || word || ' ', i, 3) COLLATE \"C\"
                  FROM unnest(string_to_array(content.normalized_text, ' ')) word,
                       generate_series(1,length(word)+1) i
                  WHERE word <> '' ORDER BY 1 LIMIT 512) AS trigrams",
        );
    }
    // Each key advances a 16-bit coverage mask once. Trace successful paths back
    // through the deduplicated states to keep only values that can participate.
    sql.push(format!(
        " FROM candidates c CROSS JOIN params t
        CROSS JOIN LATERAL (
            WITH RECURSIVE residual AS (
                SELECT * FROM terms WHERE numnode(term)>0 AND NOT c.ordinary_vector @@ term
            ), options AS (
                SELECT dense_rank() OVER (ORDER BY a.key) AS n, a.key, v.raw, {value} AS content,
                    coalesce((SELECT bit_or(bit) FROM residual WHERE {vector} @@ term),0) AS mask
                FROM jsonb_each(c.choices) a, jsonb_array_elements_text(a.value) v(raw)
                WHERE c.choice_text ? v.raw AND
                    (NOT c.selected ? a.key OR (c.selected -> a.key) ? v.raw)
            ), steps AS (
                SELECT DISTINCT n, mask FROM options
            ), reachable(n, mask) AS (
                VALUES (0::bigint, 0)
                UNION
                SELECT s.n, r.mask | s.mask FROM reachable r JOIN steps s ON s.n=r.n+1
            ), complete AS (
                SELECT * FROM reachable WHERE n=coalesce((SELECT max(n) FROM steps),0)
                  AND mask=coalesce((SELECT bit_or(bit) FROM residual),0) AND numnode(t.tsq)>0
            ), accepted(n, mask) AS (
                SELECT * FROM complete
                UNION
                SELECT r.* FROM accepted b JOIN steps s USING (n)
                JOIN reachable r ON r.n=b.n-1 AND (r.mask | s.mask)=b.mask
            ), allowed AS (
                SELECT a.* FROM options a
                WHERE EXISTS (SELECT 1 FROM reachable r JOIN accepted b ON b.n=r.n+1
                              WHERE b.n=a.n AND (r.mask | a.mask)=b.mask)"
    ));
    if fuzzy {
        sql.push(" OR NOT EXISTS (SELECT 1 FROM complete)");
    }
    sql.push(
        ")
            SELECT EXISTS (SELECT 1 FROM complete) AS exact,
              (SELECT jsonb_object_agg(key,vals) FROM
                  (SELECT key,jsonb_agg(raw) vals FROM allowed GROUP BY key) grouped) AS eligible,
              coalesce(string_agg(DISTINCT content,' ' ORDER BY content),'') AS content,
              string_agg(DISTINCT c.choice_text ->> raw,' ') AS normalized
            FROM allowed
        ) e",
    );
    if fuzzy {
        sql.push(" CROSS JOIN LATERAL (SELECT concat_ws(' ', c.ordinary_text, e.normalized) AS normalized_text) content");
    }
}

fn push_page(sql: &mut QueryBuilder<Postgres>, q: &CatalogueQuery, summary: bool) {
    let order = match q.query.sort {
        SortOrder::Relevance => "score DESC, doc_id ASC",
        SortOrder::TitleAsc => "p.title ASC, doc_id ASC",
        sort => order_by_sql(sort),
    };
    if summary {
        sql.push("), cards AS NOT MATERIALIZED (SELECT * FROM matched");
    } else {
        sql.push(
            "), cards AS MATERIALIZED (
            SELECT DISTINCT ON (doc_id) doc_id, product, variant, price_cents, availability,
                max(updated_at_ms) OVER result AS updated_at_ms, max(score) OVER result AS score
            FROM matched
            WINDOW result AS (PARTITION BY doc_id)
            ORDER BY doc_id, ",
        )
        .push(REPRESENTATIVE_ORDER);
    }
    sql.push("), page AS (SELECT c.*, row_number() OVER (ORDER BY ");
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
            SELECT 'hit' AS row_kind, m.doc_id, m.product, m.variant, ",
        );
    sql.push(if summary { "p.sku, " } else { "o.sku, " });
    sql.push(match q.mode {
        Mode::Product => "p.title",
        Mode::Variant => "o.title",
    });
    sql.push(
        " AS title, 'public' AS visibility, m.availability, m.price_cents,
             CASE WHEN m.price_cents IS NOT NULL THEN p.currency END AS currency,
             m.score, m.updated_at_ms, m.sort_pos,
             NULL::text AS facet_key, NULL::text AS facet_value, NULL::bigint AS facet_count
         FROM page m JOIN products p USING (product)",
    );
    if !summary {
        sql.push(" JOIN offers o USING (product,variant)");
    }
    sql.push(" UNION ALL
         SELECT 'total', NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,count(*)
         FROM cards",
    );
}

fn push_buckets(sql: &mut QueryBuilder<Postgres>, summary: bool) {
    let count = if summary {
        "count(*)"
    } else {
        "count(DISTINCT m.doc_id)"
    };
    sql.push(format!(
        " UNION ALL
         SELECT b.kind, NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,
                b.key, b.value, {count}
         FROM matched m
         CROSS JOIN filters f
         CROSS JOIN LATERAL (
            SELECT 'availability', NULL::text, unnest(m.availability_buckets)
            UNION ALL
            SELECT 'category', NULL, v FROM unnest(m.categories) v
            WHERE cardinality(f.categories)=0 OR v=ANY(f.categories)
            UNION ALL
            SELECT 'tag', NULL, v FROM unnest(m.tags) v
            WHERE cardinality(f.tags)=0 OR v=ANY(f.tags)
            UNION ALL
            SELECT 'attribute', a.key, v FROM jsonb_each(m.attributes) a
            CROSS JOIN LATERAL jsonb_array_elements_text(a.value) v
            WHERE NOT (f.attributes ? a.key) OR (f.attributes -> a.key) ? v
         ) b(kind,key,value)
         GROUP BY b.kind, b.key, b.value",
    ));
}
