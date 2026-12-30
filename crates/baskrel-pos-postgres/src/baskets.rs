//! Counter basket persistence and park/resume/discard lifecycle.
//! Parking never reserves inventory or touches coupon usage.

use crate::{Error, Tx, is_unique_violation, parse_u64_text, positive_i64, require_read_committed};
use baskrel_cart::selections::Selection;
use baskrel_pos::basket::{
    BasketLine, BasketLineKind, BasketStatus, CounterBasket, ManualDiscountOverride,
};
use std::collections::BTreeMap;

fn status_name(status: BasketStatus) -> &'static str {
    match status {
        BasketStatus::Active => "active",
        BasketStatus::Parked => "parked",
        BasketStatus::Committed => "committed",
        BasketStatus::Discarded => "discarded",
    }
}

async fn load_lines(
    tx: &mut Tx<'_>,
    store_id: i64,
    basket_id: i64,
) -> Result<(Vec<BasketLine>, BTreeMap<u64, Selection>), Error> {
    #[derive(sqlx::FromRow)]
    struct Row {
        line_id: String,
        description: String,
        quantity_units: i32,
        line_kind: String,
        product_id: Option<String>,
        variant_id: Option<String>,
        sku: String,
        label: String,
        unit_price_minor: i64,
        tax_class: String,
        categories_json: Option<String>,
        on_sale: Option<bool>,
        eligible: Option<bool>,
        discountable: Option<bool>,
        returnable: Option<bool>,
        unit_id: String,
        selection: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT line_id::text, description, quantity_units, line_kind,
                product_id::text, variant_id::text, sku, label, unit_price_minor,
                tax_class, categories_json::text, on_sale, eligible,
                discountable, returnable, unit_id::text, selection::text
         FROM baskrel_pos.basket_lines
         WHERE store_id = $1 AND basket_id = $2
         ORDER BY line_index",
    )
    .bind(store_id)
    .bind(basket_id)
    .fetch_all(&mut **tx)
    .await?;

    let mut lines = Vec::with_capacity(rows.len());
    let mut selections = BTreeMap::new();
    for Row {
        line_id,
        description,
        quantity_units,
        line_kind,
        product_id,
        variant_id,
        sku,
        label,
        unit_price_minor,
        tax_class,
        categories_json,
        on_sale,
        eligible,
        discountable,
        returnable,
        unit_id,
        selection,
    } in rows
    {
        let line_id = parse_u64_text(&line_id)?;
        let quantity_units = u32::try_from(quantity_units).map_err(|_| Error::Invalid)?;
        let unit_id = parse_u64_text(&unit_id)?;
        let kind = match line_kind.as_str() {
            "catalog" => {
                let cats: Vec<u64> = serde_json::from_str(&categories_json.ok_or(Error::Invalid)?)
                    .map_err(|_| Error::Invalid)?;
                BasketLineKind::Catalog {
                    product_id: parse_u64_text(&product_id.ok_or(Error::Invalid)?)?,
                    variant_id: parse_u64_text(&variant_id.ok_or(Error::Invalid)?)?,
                    sku,
                    label,
                    unit_price_minor,
                    tax_class,
                    categories: cats,
                    on_sale: on_sale.ok_or(Error::Invalid)?,
                    eligible: eligible.ok_or(Error::Invalid)?,
                    unit_id,
                }
            }
            "custom" => BasketLineKind::Custom {
                sku,
                label,
                unit_price_minor,
                tax_class,
                discountable: discountable.ok_or(Error::Invalid)?,
                returnable: returnable.ok_or(Error::Invalid)?,
                unit_id,
            },
            _ => return Err(Error::Invalid),
        };
        if let Some(raw) = selection {
            selections.insert(
                line_id,
                serde_json::from_str(&raw).map_err(|_| Error::Invalid)?,
            );
        }
        lines.push(BasketLine {
            line_id,
            description,
            quantity_units,
            kind,
        });
    }
    Ok((lines, selections))
}

async fn load_basket_inner(
    tx: &mut Tx<'_>,
    store_id: i64,
    basket_id: i64,
    for_update: bool,
) -> Result<(CounterBasket, i64, String), Error> {
    let query = if for_update {
        "SELECT register_id, status, revision, coupon_id, manual_override_json::text,
                customer_id, customer_roles::text
         FROM baskrel_pos.baskets
         WHERE store_id = $1 AND basket_id = $2
         FOR UPDATE"
    } else {
        "SELECT register_id, status, revision, coupon_id, manual_override_json::text,
                customer_id, customer_roles::text
         FROM baskrel_pos.baskets
         WHERE store_id = $1 AND basket_id = $2"
    };
    type BasketRow = (
        i64,
        String,
        i64,
        Option<i64>,
        Option<String>,
        Option<i64>,
        Option<String>,
    );
    let row: Option<BasketRow> = sqlx::query_as(query)
        .bind(store_id)
        .bind(basket_id)
        .fetch_optional(&mut **tx)
        .await?;
    let Some((register_id, status, revision, coupon_id, override_json, customer_id, roles_json)) =
        row
    else {
        return Err(Error::NotFound);
    };

    let parsed_status = match status.as_str() {
        "active" => BasketStatus::Active,
        "parked" => BasketStatus::Parked,
        "committed" => BasketStatus::Committed,
        "discarded" => BasketStatus::Discarded,
        _ => return Err(Error::Invalid),
    };
    let (lines, selections) = load_lines(tx, store_id, basket_id).await?;
    let coupon_id = coupon_id
        .map(|cid| u64::try_from(cid).map_err(|_| Error::Invalid))
        .transpose()?;
    let manual_override = override_json
        .map(|raw| serde_json::from_str::<ManualDiscountOverride>(&raw).map_err(|_| Error::Invalid))
        .transpose()?;
    let customer_id = customer_id
        .map(|cid| u64::try_from(cid).map_err(|_| Error::Invalid))
        .transpose()?;
    let customer_roles = roles_json
        .map(|raw| serde_json::from_str::<Vec<String>>(&raw).map_err(|_| Error::Invalid))
        .transpose()?;
    let rev_u64 = u64::try_from(revision).map_err(|_| Error::Invalid)?;
    let mut basket = CounterBasket::rehydrate(
        u64::try_from(basket_id).map_err(|_| Error::Invalid)?,
        u64::try_from(store_id).map_err(|_| Error::Invalid)?,
        u64::try_from(register_id).map_err(|_| Error::Invalid)?,
        parsed_status,
        rev_u64,
        lines,
        coupon_id,
        manual_override,
        customer_id,
        customer_roles,
    )?;
    basket.restore_selections(selections)?;
    Ok((basket, revision, status))
}

/// Insert or replace an active counter basket using optimistic revision control
/// without reserving stock or coupon usage.
///
/// - `expected_revision == None`: create a new basket row expecting none to exist,
///   persisting `basket.revision()`. Returns [`Error::Conflict`] if the row already exists.
/// - `expected_revision == Some(expected)`: update an existing active basket whose
///   stored revision equals `expected` (else [`Error::Stale`]), requiring
///   `basket.revision() > expected` (else [`Error::Stale`]).
///
/// Returns the persisted revision.
pub async fn save_basket(
    tx: &mut Tx<'_>,
    basket: &CounterBasket,
    expected_revision: Option<u64>,
) -> Result<u64, Error> {
    require_read_committed(tx).await?;
    if basket.status() != BasketStatus::Active {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }
    let store_id = positive_i64(basket.store())?;
    let basket_id = positive_i64(basket.basket_id())?;
    let register_id = positive_i64(basket.register_id())?;
    let new_rev_u64 = basket.revision();
    let new_rev_i64 = i64::try_from(new_rev_u64).map_err(|_| Error::Invalid)?;
    let coupon_id = basket.coupon_id().map(positive_i64).transpose()?;
    let override_json = basket
        .manual_override()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| Error::Invalid)?;
    let customer_id = basket.customer_id().map(positive_i64).transpose()?;
    let customer_roles_json = basket
        .customer_roles()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| Error::Invalid)?;

    if let Some(expected) = expected_revision {
        let existing: Option<(i64, String, i64)> = sqlx::query_as(
            "SELECT register_id, status, revision FROM baskrel_pos.baskets
             WHERE store_id = $1 AND basket_id = $2
             FOR UPDATE",
        )
        .bind(store_id)
        .bind(basket_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((ereg, status, revision)) = existing else {
            return Err(Error::NotFound);
        };
        if ereg != register_id {
            return Err(Error::Conflict);
        }
        if status != "active" {
            return Err(Error::Pos(baskrel_pos::Error::InvalidState));
        }
        let current_rev = u64::try_from(revision).map_err(|_| Error::Invalid)?;
        if current_rev != expected || new_rev_u64 <= expected {
            return Err(Error::Stale);
        }
        sqlx::query(
            "UPDATE baskrel_pos.baskets
             SET revision = $3,
                 coupon_id = $4,
                 manual_override_json = $5::text::jsonb,
                 customer_id = $6,
                 customer_roles = $7::text::jsonb
             WHERE store_id = $1 AND basket_id = $2",
        )
        .bind(store_id)
        .bind(basket_id)
        .bind(new_rev_i64)
        .bind(coupon_id)
        .bind(override_json)
        .bind(customer_id)
        .bind(customer_roles_json)
        .execute(&mut **tx)
        .await?;
        sqlx::query("DELETE FROM baskrel_pos.basket_lines WHERE store_id = $1 AND basket_id = $2")
            .bind(store_id)
            .bind(basket_id)
            .execute(&mut **tx)
            .await?;
    } else {
        sqlx::query(
            "INSERT INTO baskrel_pos.baskets
             (store_id, basket_id, register_id, status, revision, coupon_id,
              manual_override_json, customer_id, customer_roles)
             VALUES ($1, $2, $3, 'active', $4, $5, $6::text::jsonb, $7, $8::text::jsonb)",
        )
        .bind(store_id)
        .bind(basket_id)
        .bind(register_id)
        .bind(new_rev_i64)
        .bind(coupon_id)
        .bind(override_json)
        .bind(customer_id)
        .bind(customer_roles_json)
        .execute(&mut **tx)
        .await
        .map_err(|err| {
            if is_unique_violation(&err) {
                Error::Conflict
            } else {
                Error::Database(err)
            }
        })?;
    }

    for (idx, line) in basket.lines().iter().enumerate() {
        let line_index = i32::try_from(idx).map_err(|_| Error::Invalid)?;
        let qty = i32::try_from(line.quantity_units).map_err(|_| Error::Invalid)?;
        let (
            line_kind,
            product_id,
            variant_id,
            sku,
            label,
            unit_price_minor,
            tax_class,
            categories_json,
            on_sale,
            eligible,
            discountable,
            returnable,
            unit_id,
        ) = match &line.kind {
            BasketLineKind::Catalog {
                product_id,
                variant_id,
                sku,
                label,
                unit_price_minor,
                tax_class,
                categories,
                on_sale,
                eligible,
                unit_id,
            } => (
                "catalog",
                Some(product_id.to_string()),
                Some(variant_id.to_string()),
                sku,
                label,
                *unit_price_minor,
                tax_class,
                Some(serde_json::to_string(categories).map_err(|_| Error::Invalid)?),
                Some(*on_sale),
                Some(*eligible),
                None,
                None,
                unit_id.to_string(),
            ),
            BasketLineKind::Custom {
                sku,
                label,
                unit_price_minor,
                tax_class,
                discountable,
                returnable,
                unit_id,
            } => (
                "custom",
                None,
                None,
                sku,
                label,
                *unit_price_minor,
                tax_class,
                None,
                None,
                None,
                Some(*discountable),
                Some(*returnable),
                unit_id.to_string(),
            ),
        };
        sqlx::query(
            "INSERT INTO baskrel_pos.basket_lines
             (store_id, basket_id, line_index, line_id, description, quantity_units,
              line_kind, product_id, variant_id, sku, label, unit_price_minor, tax_class,
              categories_json, on_sale, eligible, discountable, returnable, unit_id, selection)
             VALUES ($1, $2, $3, $4::text::numeric, $5, $6,
                     $7, $8::text::numeric, $9::text::numeric, $10, $11, $12, $13,
                     $14::text::jsonb, $15, $16, $17, $18, $19::text::numeric, $20::text::jsonb)",
        )
        .bind(store_id)
        .bind(basket_id)
        .bind(line_index)
        .bind(line.line_id.to_string())
        .bind(&line.description)
        .bind(qty)
        .bind(line_kind)
        .bind(product_id)
        .bind(variant_id)
        .bind(sku)
        .bind(label)
        .bind(unit_price_minor)
        .bind(tax_class)
        .bind(categories_json)
        .bind(on_sale)
        .bind(eligible)
        .bind(discountable)
        .bind(returnable)
        .bind(unit_id)
        .bind(
            basket
                .selection(line.line_id)
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| Error::Invalid)?,
        )
        .execute(&mut **tx)
        .await?;
    }
    Ok(new_rev_u64)
}

/// Load a persisted counter basket under `READ COMMITTED`.
pub async fn load_basket(
    tx: &mut Tx<'_>,
    store: u64,
    basket_id: u64,
) -> Result<CounterBasket, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let basket_id = positive_i64(basket_id)?;
    let (basket, _, _) = load_basket_inner(tx, store_id, basket_id, false).await?;
    Ok(basket)
}

async fn transition_basket(
    tx: &mut Tx<'_>,
    store: u64,
    basket_id: u64,
    apply_fn: impl FnOnce(&mut CounterBasket) -> Result<(), baskrel_pos::Error>,
) -> Result<CounterBasket, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let basket_id = positive_i64(basket_id)?;
    let (mut basket, revision, _) = load_basket_inner(tx, store_id, basket_id, true).await?;
    apply_fn(&mut basket)?;
    let _ = revision;
    let next_rev = i64::try_from(basket.revision()).map_err(|_| Error::Invalid)?;
    sqlx::query(
        "UPDATE baskrel_pos.baskets SET status = $3, revision = $4
         WHERE store_id = $1 AND basket_id = $2",
    )
    .bind(store_id)
    .bind(basket_id)
    .bind(status_name(basket.status()))
    .bind(next_rev)
    .execute(&mut **tx)
    .await?;
    Ok(basket)
}

/// Park an active counter basket (zero inventory or coupon calls).
pub async fn park_basket(
    tx: &mut Tx<'_>,
    store: u64,
    basket_id: u64,
) -> Result<CounterBasket, Error> {
    transition_basket(tx, store, basket_id, CounterBasket::park).await
}

/// Resume a parked counter basket back to active status.
pub async fn resume_basket(
    tx: &mut Tx<'_>,
    store: u64,
    basket_id: u64,
) -> Result<CounterBasket, Error> {
    transition_basket(tx, store, basket_id, CounterBasket::resume).await
}

/// Discard an active or parked counter basket.
pub async fn discard_basket(
    tx: &mut Tx<'_>,
    store: u64,
    basket_id: u64,
) -> Result<CounterBasket, Error> {
    transition_basket(tx, store, basket_id, CounterBasket::discard).await
}

/// List all parked baskets for one store and register ordered by `basket_id`.
pub async fn list_parked_baskets(
    tx: &mut Tx<'_>,
    store: u64,
    register_id: u64,
) -> Result<Vec<CounterBasket>, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let register_id = positive_i64(register_id)?;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT basket_id FROM baskrel_pos.baskets
         WHERE store_id = $1 AND register_id = $2 AND status = 'parked'
         ORDER BY basket_id",
    )
    .bind(store_id)
    .bind(register_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut baskets = Vec::with_capacity(ids.len());
    for id in ids {
        let (basket, _, _) = load_basket_inner(tx, store_id, id, false).await?;
        baskets.push(basket);
    }
    Ok(baskets)
}

pub(crate) async fn lock_for_checkout(
    tx: &mut Tx<'_>,
    store_id: i64,
    register_id: i64,
    basket_id: i64,
    replayed: bool,
) -> Result<(CounterBasket, i64), Error> {
    let (basket, revision, status) = load_basket_inner(tx, store_id, basket_id, true).await?;
    if positive_i64(basket.register_id())? != register_id {
        return Err(Error::Conflict);
    }
    let expected_status = if replayed { "committed" } else { "active" };
    if status != expected_status {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }
    Ok((basket, revision))
}

pub(crate) async fn mark_committed_locked(
    tx: &mut Tx<'_>,
    store_id: i64,
    basket_id: i64,
    revision: i64,
) -> Result<(), Error> {
    let next_rev = revision.checked_add(1).ok_or(Error::Invalid)?;
    sqlx::query(
        "UPDATE baskrel_pos.baskets SET status = 'committed', revision = $3
         WHERE store_id = $1 AND basket_id = $2",
    )
    .bind(store_id)
    .bind(basket_id)
    .bind(next_rev)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
