//! Identical store code, built against each compared revision. It uses only
//! interfaces of 0.43.0, except where build.rs detects newer migrations.
//! Arguments: `old|new DUMP CASE_FILE...`. Prints one JSON object of
//! observations. No argument or setting names a database: each run makes its
//! own PostgreSQL cluster, starts its server as a child and removes both.
//! `old` seeds a store, reads it back and writes it to the new file `DUMP`.
//! `new` restores `DUMP` into its own cluster, migrates and reads that copy,
//! and seeds a second, empty store. Reading observes what is stored, sends
//! every command again and observes it once more. What Core stores is also
//! compared around each retry, immediate or later.
use baskrel_cart::{Kind, Line, Promotion, Quote, SpendBasis, quote};
use baskrel_inventory::Action;
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_orders::{Order, Reason, Stamp};
use baskrel_orders_postgres::{Command, Currency, accept, cancel, load};
use baskrel_postgres::transaction;
use baskrel_pricing::{QuantitySchedule, QuantityTier, SellingUnit, Tier};
use baskrel_reports::{Cell, Column, Definition, Fact, Kind as ColumnKind, Schema};
use baskrel_store_check::record;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity, Rounding};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection, postgres::PgConnectOptions};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cad;

impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

/// One made-up shop. Money is in cents, quantities are whole units and tax
/// rates are parts per million.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    #[serde(default)]
    round_at_subtotal: bool,
    /// `[minimum spend, basis points]`, starting at a spend of zero.
    #[serde(default)]
    discount_tiers: Vec<(i64, u16)>,
    shipping: Option<Shipping>,
    products: Vec<Product>,
    orders: Vec<Purchase>,
    #[serde(default)]
    corrections: Vec<Count>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shipping {
    fee: i64,
    free_from: Option<i64>,
    #[serde(default)]
    tax_ppm: Vec<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Product {
    id: i64,
    on_hand: i64,
    /// Empty means zero rated.
    #[serde(default)]
    tax_ppm: Vec<u32>,
    prices: Vec<Price>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Price {
    min: i64,
    max: Option<i64>,
    price: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Purchase {
    id: i64,
    /// `[product id, units]`
    lines: Vec<(i64, i64)>,
    finish: Finish,
}

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Finish {
    Sold,
    Cancelled,
    Held,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Count {
    product: i64,
    on_hand: i64,
    reason: String,
}

type Seen = Map<String, Value>;
type Outcome<T> = Result<T, String>;

fn text(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

/// Record a result, so that a changed refusal is a difference and not a crash.
fn outcome<T: std::fmt::Debug>(result: Result<T, impl std::fmt::Debug>) -> Value {
    match result {
        Ok(value) => json!(text(value)),
        Err(error) => json!({"refused": text(error)}),
    }
}

fn cash(minor: i64) -> Money<Cad> {
    Money::from_minor(minor, Cad)
}

fn units(n: i64) -> i64 {
    n.checked_mul(1000).expect("quantity too large")
}

fn rates(ppm: &[u32]) -> Vec<Rate> {
    ppm.iter()
        .map(|&ppm| Rate {
            revision_id: i64::from(ppm),
            #[cfg(baskrel_rate_code)]
            code: None,
            ppm,
            compound: false,
        })
        .collect()
}

fn treatment(rates: &[Rate]) -> Treatment<'_> {
    if rates.is_empty() {
        Treatment::ZeroRated
    } else {
        Treatment::Taxable(rates)
    }
}

/// Price an order the way a store would: quantity tiers, then the spend
/// discount, then shipping on the discounted goods, then tax.
fn price(case: &Case, purchase: &Purchase) -> Outcome<Quote<Cad, i64>> {
    let products: Vec<_> = purchase
        .lines
        .iter()
        .map(|&(id, n)| {
            let product = case.products.iter().find(|p| p.id == id);
            let product = product.ok_or_else(|| format!("unknown product {id}"))?;
            Ok((product, n, rates(&product.tax_ppm)))
        })
        .collect::<Outcome<_>>()?;
    let mut lines = Vec::new();
    for (product, n, rates) in &products {
        let tiers: Vec<_> = product
            .prices
            .iter()
            .zip(1u32..)
            .map(|(p, offer)| QuantityTier {
                offer,
                minimum: units(p.min),
                maximum: p.max.map(units),
                price: cash(p.price),
            })
            .collect();
        let unit = SellingUnit::new(product.id, 1000, 1).map_err(text)?;
        let quantity = Quantity::from_thousandths(units(*n), product.id);
        let tier = QuantitySchedule::new(unit, &tiers)
            .map_err(text)?
            .quote(quantity, Rounding::Exact)
            .map_err(text)?;
        lines.push(Line {
            id: u64::try_from(product.id).map_err(text)?,
            kind: Kind::Product {
                unit_price: tier.unit_price.per(product.id),
                quantity,
                eligible: true,
            },
            treatment: treatment(rates),
        });
    }
    let tiers: Vec<_> = case
        .discount_tiers
        .iter()
        .map(|&(spend, points)| Tier::new(spend, points))
        .collect();
    let promotion = if tiers.is_empty() {
        Promotion::None
    } else {
        Promotion::Tiered {
            tiers: &tiers,
            basis: SpendBasis::Merchandise,
        }
    };
    let rounding = if case.round_at_subtotal {
        RoundAt::Subtotal
    } else {
        RoundAt::Line
    };
    let goods = quote(&lines, promotion, rounding).map_err(text)?;
    let Some(shipping) = &case.shipping else {
        return Ok(goods);
    };
    let request = baskrel_shipping::Request {
        destination: (),
        zone: 1,
        merchandise: goods
            .totals
            .merchandise
            .checked_sub(goods.totals.discount)
            .map_err(text)?,
        free_eligible: true,
    };
    let rate = |service, fee, free_from: Option<i64>| baskrel_shipping::Rate {
        zone: 1,
        service,
        fee: cash(fee),
        free_from: free_from.map(cash),
        tax_class: 1,
        revision: 1,
        expires_at: UNIX_EPOCH + Duration::from_secs(60),
    };
    let mut services = vec![rate(1, shipping.fee, None)];
    services.extend(shipping.free_from.map(|floor| rate(2, 0, Some(floor))));
    let fee = baskrel_shipping::offers(&request, &services, UNIX_EPOCH)
        .map_err(text)?
        .iter()
        .map(|offer| offer.amount.minor)
        .min()
        .ok_or("no shipping offer")?;
    let shipping_rates = rates(&shipping.tax_ppm);
    lines.push(Line {
        id: u64::MAX >> 1,
        kind: Kind::Shipping(cash(fee)),
        treatment: treatment(&shipping_rates),
    });
    quote(&lines, promotion, rounding).map_err(text)
}

fn order(case: &Case, purchase: &Purchase) -> Outcome<Order<Cad, i64>> {
    let stamp = Stamp {
        actor: 1,
        at_ms: 1000,
    };
    Order::new(price(case, purchase)?, stamp).map_err(text)
}

fn shown(quote: &Quote<Cad, i64>) -> Value {
    let lines: Vec<_> = quote
        .lines
        .iter()
        .map(|line| {
            let (unit_price, quantity) = match line.kind {
                Kind::Product {
                    unit_price,
                    quantity,
                    ..
                } => (
                    unit_price.exact_total(Quantity::from_thousandths(1000, quantity.unit)),
                    Some(quantity.thousandths),
                ),
                Kind::Shipping(amount) | Kind::Fee(amount) => (Ok(amount.into()), None),
                #[allow(unreachable_patterns)]
                _ => return json!({"refused": "unsupported line kind"}),
            };
            json!({
                "id": line.id,
                "unit_price_scaled": unit_price.map(|p| p.scaled().to_string()).map_err(text),
                "quantity": quantity,
                "discount": line.discount.minor,
                "net": line.assessment.net.minor,
                "tax": line.assessment.components.iter()
                    .map(|c| [i64::from(c.rate.ppm), c.amount.minor])
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    let t = quote.totals;
    json!({
        "lines": lines,
        "merchandise": t.merchandise.minor,
        "discount": t.discount.minor,
        "shipping": t.shipping.minor,
        "net": t.net.minor,
        "tax": t.tax.minor,
        "gross": t.gross.minor,
    })
}

/// Stable numbering within one case, shared by both revisions.
struct Shop<'a> {
    case: &'a Case,
    location: i64,
}

impl Shop<'_> {
    fn order_id(&self, purchase: &Purchase) -> i64 {
        self.location * 1_000_000 + purchase.id
    }

    fn hold(&self, purchase: &Purchase) -> String {
        format!("{}-order-{}", self.case.name, purchase.id)
    }

    #[cfg(baskrel_counts)]
    fn count(&self, number: u32, count: &Count) -> String {
        format!("{}-count-{}-{number}", self.case.name, count.product)
    }

    fn key(&self, product: i64) -> Key {
        Key {
            location: self.location,
            variant: product,
        }
    }

    fn demand(&self, purchase: &Purchase) -> Vec<Quantity<Key>> {
        purchase
            .lines
            .iter()
            .map(|&(id, n)| Quantity::from_thousandths(units(n), self.key(id)))
            .collect()
    }
}

/// The commands which take one order to its finish, in order.
fn commands(purchase: &Purchase) -> &'static [&'static str] {
    match purchase.finish {
        Finish::Held => &["accept", "reserve"],
        Finish::Sold | Finish::Cancelled => &["accept", "reserve", "finish"],
    }
}

/// Send one command of an order, exactly as the first time.
async fn send(
    db: &mut PgConnection,
    shop: &Shop<'_>,
    purchase: &Purchase,
    order: &Order<Cad, i64>,
    what: &str,
) -> Value {
    let (id, hold) = (shop.order_id(purchase), shop.hold(purchase));
    match what {
        "accept" => outcome(
            transaction(db, async |tx| {
                accept(
                    tx,
                    id,
                    &baskrel_orders_postgres::OrderMeta::for_store(1),
                    order,
                )
                .await
            })
            .await,
        ),
        "reserve" => {
            let demand = shop.demand(purchase);
            outcome(
                transaction(db, async |tx| {
                    stock::reserve(tx, &hold, "web", i64::MAX, &demand).await
                })
                .await,
            )
        }
        _ if purchase.finish == Finish::Sold => outcome(
            transaction(db, async |tx| {
                stock::transition(tx, &hold, Action::Capture).await
            })
            .await,
        ),
        _ => {
            let command = Command {
                id: 1,
                expected: 0,
                stamp: Stamp {
                    actor: 1,
                    at_ms: 2000,
                },
                action: baskrel_orders::Action::<Cad, i64>::Cancel(Reason::CustomerRequest),
            };
            outcome(transaction(db, async |tx| cancel(tx, id, Cad, &hold, 0, command).await).await)
        }
    }
}

/// Every row Core stores, for every shop, by table.
async fn stored_rows(db: &mut PgConnection) -> Outcome<BTreeMap<String, Vec<String>>> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I', schemaname, tablename) FROM pg_tables
         WHERE starts_with(schemaname, 'baskrel_')",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    let mut stored = BTreeMap::new();
    for table in tables {
        // The name is quoted and comes from our own cluster's catalogue.
        let rows = format!("SELECT to_jsonb(t)::text FROM {table} t ORDER BY 1");
        let rows: Vec<String> = sqlx::query_scalar(AssertSqlSafe(rows))
            .fetch_all(&mut *db)
            .await
            .map_err(text)?;
        stored.insert(table, rows);
    }
    Ok(stored)
}

/// Send a command again and compare what is stored just before and after, so
/// that a change which a later retry puts back still shows. A change is kept as
/// a replay effect named `what` below its shop, which nothing can excuse.
async fn retry(
    db: &mut PgConnection,
    shop: &Shop<'_>,
    what: &str,
    seen: &mut Seen,
    command: impl AsyncFnOnce(&mut PgConnection) -> Value,
) -> Outcome<Value> {
    let mut before = stored_rows(db).await?;
    let value = command(db).await;
    let mut after = stored_rows(db).await?;
    if before != after {
        let same: Vec<_> = before
            .iter()
            .filter(|&(table, rows)| after.get(table) == Some(rows))
            .map(|(table, _)| table.clone())
            .collect();
        for table in same {
            before.remove(&table);
            after.remove(&table);
        }
        let key = format!("{}/{what}_state", shop.case.name);
        record(seen, format!("replayed/{key}"), json!(after))?;
        record(seen, key, json!(before))?;
    }
    Ok(value)
}

async fn run_case(db: &mut PgConnection, shop: &Shop<'_>, seen: &mut Seen) -> Outcome<()> {
    let name = &shop.case.name;
    for product in &shop.case.products {
        sqlx::query(
            "INSERT INTO baskrel_inventory.balances(location_id,variant_id,on_hand)
             VALUES($1,$2,$3)",
        )
        .bind(shop.location)
        .bind(product.id)
        .bind(units(product.on_hand))
        .execute(&mut *db)
        .await
        .map_err(text)?;
    }
    for purchase in &shop.case.orders {
        let prefix = format!("{name}/order/{}", purchase.id);
        let order = match order(shop.case, purchase) {
            Ok(order) => order,
            Err(error) => {
                record(seen, format!("{prefix}/quote"), json!({"refused": error}))?;
                continue;
            }
        };
        record(seen, format!("{prefix}/quote"), shown(order.original()))?;
        for &what in commands(purchase) {
            let value = send(db, shop, purchase, &order, what).await;
            record(seen, format!("{prefix}/{what}"), value)?;
        }
        for &what in commands(purchase) {
            let attempt = format!("order/{}/{what}_replay", purchase.id);
            let value = retry(db, shop, &attempt, seen, async |db| {
                send(db, shop, purchase, &order, what).await
            })
            .await?;
            record(seen, format!("{name}/{attempt}"), value)?;
        }
    }
    // Numbered, since a case may count one product more than once.
    for (number, count) in (1..).zip(&shop.case.corrections) {
        let attempt = format!("product/{}/correction_{number}", count.product);
        let value = correct(db, shop, number, count).await;
        record(seen, format!("{name}/{attempt}"), value)?;
        let attempt = format!("{attempt}_replay");
        let value = retry(db, shop, &attempt, seen, async |db| {
            correct(db, shop, number, count).await
        })
        .await?;
        record(seen, format!("{name}/{attempt}"), value)?;
    }
    Ok(())
}

async fn on_hand(db: &mut PgConnection, key: Key) -> Outcome<i64> {
    sqlx::query_scalar(
        "SELECT on_hand FROM baskrel_inventory.balances WHERE location_id=$1 AND variant_id=$2",
    )
    .bind(key.location)
    .bind(key.variant)
    .fetch_one(db)
    .await
    .map_err(text)
}

/// Core's correction where it exists. Before that a store edited the balance.
/// The observation is the count afterwards, which both must agree on.
async fn correct(db: &mut PgConnection, shop: &Shop<'_>, number: u32, count: &Count) -> Value {
    let key = shop.key(count.product);
    let target = units(count.on_hand);
    #[cfg(not(baskrel_counts))]
    let _ = number;
    #[cfg(baskrel_counts)]
    let result: Outcome<()> = {
        let request = shop.count(number, count);
        // An exact retry repeats the count the first attempt expected.
        let expected: Outcome<i64> = sqlx::query_scalar(
            "SELECT COALESCE(
                (SELECT expected FROM baskrel_inventory.counts
                 WHERE location_id=$1 AND variant_id=$2 AND request_key=$3),
                (SELECT on_hand FROM baskrel_inventory.balances
                 WHERE location_id=$1 AND variant_id=$2))",
        )
        .bind(key.location)
        .bind(key.variant)
        .bind(&request)
        .fetch_one(&mut *db)
        .await
        .map_err(text);
        match expected {
            Ok(expected_on_hand) => transaction(db, async |tx| {
                let correction = stock::Correction {
                    expected_on_hand,
                    on_hand: Quantity::from_thousandths(target, key),
                    reason: &count.reason,
                };
                stock::correct(tx, &request, correction).await
            })
            .await
            .map(|_| ())
            .map_err(text),
            Err(error) => Err(error),
        }
    };
    #[cfg(not(baskrel_counts))]
    let result: Outcome<()> = {
        assert!(
            !count.reason.trim().is_empty(),
            "a correction needs a reason"
        );
        sqlx::query(
            "UPDATE baskrel_inventory.balances SET on_hand=$3
             WHERE location_id=$1 AND variant_id=$2",
        )
        .bind(key.location)
        .bind(key.variant)
        .bind(target)
        .execute(&mut *db)
        .await
        .map(|_| ())
        .map_err(text)
    };
    match (result, on_hand(db, key).await) {
        (Ok(()), Ok(after)) => json!(after),
        (Err(error), _) | (_, Err(error)) => json!({"refused": error}),
    }
}

/// What is stored: accepted orders, stock and sales.
async fn observe(db: &mut PgConnection, shop: &Shop<'_>, seen: &mut Seen) -> Outcome<()> {
    let name = &shop.case.name;
    let (mut sold_orders, mut sold_gross) = (0, 0i64);
    for purchase in &shop.case.orders {
        let id = shop.order_id(purchase);
        let hold = shop.hold(purchase);
        let stored = transaction(db, async |tx| load::<_, i64>(tx, id, Cad).await).await;
        let state: Option<String> = sqlx::query_scalar(
            "SELECT state FROM baskrel_inventory.reservations WHERE request_key=$1",
        )
        .bind(&hold)
        .fetch_optional(&mut *db)
        .await
        .map_err(text)?;
        let stored = match stored {
            Ok(order) => {
                if state.as_deref() == Some("captured") {
                    sold_orders += 1;
                    sold_gross += order.totals().gross.minor;
                }
                json!({
                    "accepted": shown(order.original()),
                    "status": text(order.status()),
                    "owed": order.totals().gross.minor,
                    "revisions": order.history().len(),
                    "reservation": state,
                })
            }
            Err(error) => json!({"refused": text(error)}),
        };
        record(seen, format!("{name}/order/{}/stored", purchase.id), stored)?;
    }
    let keys: Vec<_> = shop.case.products.iter().map(|p| shop.key(p.id)).collect();
    let positions = stock::availability(db, "web", &keys).await.map_err(text)?;
    for (key, position) in &positions {
        record(
            seen,
            format!("{name}/product/{}/stock", key.variant),
            json!({
                "on_hand": position.on_hand.thousandths,
                "held": position.held.thousandths,
                "available": position.available.thousandths,
            }),
        )?;
    }
    // Every reservation and order of this shop, so that an extra one shows.
    let reservations: Vec<(String, String, String, i64, i64, i64)> = sqlx::query_as(
        "SELECT r.request_key,r.channel,r.state,l.variant_id,l.quantity,l.remaining
         FROM baskrel_inventory.reservations r
         JOIN baskrel_inventory.claim_lines l USING(request_key)
         WHERE l.location_id=$1 ORDER BY r.request_key,l.variant_id",
    )
    .bind(shop.location)
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    record(seen, format!("{name}/reservations"), json!(reservations))?;
    let order_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT order_id FROM baskrel_orders.orders
         WHERE order_id/1000000=$1 ORDER BY order_id",
    )
    .bind(shop.location)
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    record(seen, format!("{name}/order_ids"), json!(order_ids))?;
    // A sale is a capture less restocks. A corrected count is neither.
    let rows: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT request_key,variant_id,delta FROM baskrel_inventory.stock_history
         WHERE location_id=$1 AND kind IN ('capture','restock')
         ORDER BY request_key,variant_id,kind",
    )
    .bind(shop.location)
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    let schema = Schema::new(
        "sales",
        vec![
            Column::new("product", "Product", ColumnKind::Text),
            Column::new("units", "Units", ColumnKind::Integer),
        ],
    )
    .map_err(text)?;
    let definition: Definition = serde_json::from_value(json!({
        "dataset": "sales",
        "columns": ["product", "units"],
        "group_by": ["product"],
        "sort": {"key": "product", "descending": false},
    }))
    .map_err(text)?;
    let facts = rows
        .iter()
        .enumerate()
        .map(|(i, (request, product, delta))| Fact {
            id: format!("{request}/{product}/{i}"),
            cells: vec![Cell::Text(product.to_string()), Cell::Number(-delta)],
        });
    let table = schema.run(&definition, |_| true, facts).map_err(text)?;
    record(
        seen,
        format!("{name}/sales"),
        json!({
            "orders": sold_orders,
            "gross": sold_gross,
            "units_by_product": table.rows,
            "totals": table.totals,
        }),
    )
}

/// Send every stored command again. Nothing may be duplicated, so the caller
/// observes the orders, stock and sales once more afterwards.
async fn replay(db: &mut PgConnection, shop: &Shop<'_>, seen: &mut Seen) -> Outcome<()> {
    let name = &shop.case.name;
    for purchase in &shop.case.orders {
        let prefix = format!("{name}/order/{}", purchase.id);
        match order(shop.case, purchase) {
            Ok(order) => {
                for &what in commands(purchase) {
                    // Named apart from the immediate retries of `run_case`.
                    let attempt = match what {
                        "accept" => "replay".into(),
                        _ => format!("{what}_again"),
                    };
                    let attempt = format!("order/{}/{attempt}", purchase.id);
                    let value = retry(db, shop, &attempt, seen, async |db| {
                        send(db, shop, purchase, &order, what).await
                    })
                    .await?;
                    record(seen, format!("{name}/{attempt}"), value)?;
                }
            }
            Err(error) => {
                record(seen, format!("{prefix}/replay"), json!({"refused": error}))?;
            }
        }
        let copies: i64 =
            sqlx::query_scalar("SELECT count(*) FROM baskrel_orders.orders WHERE order_id=$1")
                .bind(shop.order_id(purchase))
                .fetch_one(&mut *db)
                .await
                .map_err(text)?;
        record(seen, format!("{prefix}/copies"), json!(copies))?;
    }
    // A correction can only be retried where `correct` recorded it.
    #[cfg(baskrel_counts)]
    for (number, count) in (1..).zip(&shop.case.corrections) {
        let recorded: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM baskrel_inventory.counts
             WHERE location_id=$1 AND variant_id=$2 AND kind='correction' AND request_key=$3)",
        )
        .bind(shop.location)
        .bind(count.product)
        .bind(shop.count(number, count))
        .fetch_one(&mut *db)
        .await
        .map_err(text)?;
        if recorded {
            let attempt = format!("product/{}/correction_{number}_again", count.product);
            let value = retry(db, shop, &attempt, seen, async |db| {
                correct(db, shop, number, count).await
            })
            .await?;
            if value.get("refused").is_some() {
                record(seen, format!("{name}/{attempt}"), value)?;
            }
        }
    }
    Ok(())
}

/// One more unit than is available must be refused. Always rolled back.
async fn oversell(db: &mut PgConnection, shop: &Shop<'_>, seen: &mut Seen) -> Outcome<()> {
    let name = &shop.case.name;
    let keys: Vec<_> = shop.case.products.iter().map(|p| shop.key(p.id)).collect();
    let positions = stock::availability(db, "web", &keys).await.map_err(text)?;
    for (key, position) in positions {
        let too_many = Quantity::from_thousandths(position.available.thousandths + 1000, key);
        let mut tx = db.begin().await.map_err(text)?;
        let request = format!("{name}-too-many-{}", key.variant);
        let result = stock::reserve(&mut tx, &request, "web", i64::MAX, &[too_many]).await;
        tx.rollback().await.map_err(text)?;
        let observation = format!("{name}/product/{}/oversell", key.variant);
        record(seen, observation, outcome(result))?;
    }
    Ok(())
}

/// Observe every shop, send every shop's commands again, then observe every
/// shop again, so that a replay which reaches into another shop still shows.
/// `after_replay` lets a test stand in for such a defect.
async fn check(
    db: &mut PgConnection,
    cases: &[Case],
    seen: &mut Seen,
    after_replay: impl AsyncFn(&mut PgConnection, &Shop<'_>) -> Outcome<()>,
) -> Outcome<()> {
    let mut first = Seen::new();
    for shop in shops(cases) {
        observe(db, &shop, &mut first).await?;
    }
    for shop in shops(cases) {
        replay(db, &shop, seen).await?;
        after_replay(db, &shop).await?;
    }
    let mut again = Seen::new();
    for shop in shops(cases) {
        observe(db, &shop, &mut again).await?;
    }
    // Something which a replay made disappear is a change too.
    for key in first.keys() {
        if !again.contains_key(key) {
            record(&mut again, key.clone(), Value::Null)?;
        }
    }
    record_all(seen, "", first)?;
    record_all(seen, "replayed/", again)?;
    for shop in shops(cases) {
        oversell(db, &shop, seen).await?;
    }
    Ok(())
}

async fn nothing(_: &mut PgConnection, _: &Shop<'_>) -> Outcome<()> {
    Ok(())
}

/// A store's own populated table, tied to Core by a foreign key.
async fn add_store_table(db: &mut PgConnection) -> Outcome<()> {
    sqlx::raw_sql(
        "CREATE SCHEMA store_check;
         CREATE TABLE store_check.tickets (
             order_id bigint PRIMARY KEY REFERENCES baskrel_orders.orders(order_id),
             counter text NOT NULL
         );
         INSERT INTO store_check.tickets
         SELECT order_id, 'counter-' || order_id % 3 FROM baskrel_orders.orders",
    )
    .execute(db)
    .await
    .map_err(text)?;
    Ok(())
}

async fn observe_store_table(db: &mut PgConnection, seen: &mut Seen) -> Outcome<()> {
    let rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT order_id,counter FROM store_check.tickets ORDER BY order_id")
            .fetch_all(&mut *db)
            .await
            .map_err(text)?;
    if rows.is_empty() {
        return Err("the store's own table is empty".into());
    }
    let constraint: Option<(String, bool)> = sqlx::query_as(
        "SELECT pg_get_constraintdef(oid), convalidated FROM pg_constraint
         WHERE conrelid='store_check.tickets'::regclass AND contype='f'",
    )
    .fetch_optional(&mut *db)
    .await
    .map_err(text)?;
    let orphan = sqlx::query("INSERT INTO store_check.tickets VALUES (-1, 'orphan')")
        .execute(db)
        .await;
    record(seen, "store-table/rows".into(), json!(rows))?;
    record(seen, "store-table/foreign_key".into(), json!(constraint))?;
    let refused = json!(orphan.is_err());
    record(seen, "store-table/refuses_orphan".into(), refused)
}

/// A cluster this process made and whose server is its own child. Nothing else
/// is ever connected to, so ownership does not rest on what a server says.
struct Cluster {
    directory: PathBuf,
    server: Option<Child>,
}

/// PostgreSQL tools get no inherited setting and an empty home.
fn tool(name: &str, home: &Path) -> Process {
    let mut command = Process::new(name);
    command.env_clear().env("HOME", home).env("LC_ALL", "C");
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
}

/// Run a tool to completion. Standard output is left for observations.
fn complete(command: &mut Process) -> Outcome<()> {
    let output = command.output().map_err(|e| format!("{command:?}: {e}"))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{:?}: {said}", command.get_program()));
    }
    Ok(())
}

impl Cluster {
    async fn start() -> Outcome<Self> {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(text)?
            .as_nanos();
        // `/tmp` keeps the socket path short. Creating fails if anything, even
        // a link, is already there, so what follows is inside our directory.
        let directory = PathBuf::from(format!(
            "/tmp/baskrel-check.{}.{unique}",
            std::process::id()
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .map_err(text)?;
        let mut cluster = Self {
            directory,
            server: None,
        };
        let data = cluster.directory.join("data");
        complete(
            tool("initdb", &cluster.directory)
                .arg("-D")
                .arg(&data)
                .args(["-U", "postgres", "--no-locale", "-E", "UTF8"])
                .args(["--auth-local=trust", "--auth-host=reject"]),
        )?;
        let log = cluster.directory.join("server.log");
        let out = std::fs::File::create(&log).map_err(text)?;
        let server = tool("postgres", &cluster.directory)
            .arg("-D")
            .arg(&data)
            .arg("-k")
            .arg(&cluster.directory)
            .args(["-h", "", "-p", "5432"])
            .stdin(Stdio::null())
            .stdout(out.try_clone().map_err(text)?)
            .stderr(out)
            .spawn()
            .map_err(|e| format!("postgres: {e}"))?;
        let server = cluster.server.insert(server);
        for _ in 0..600 {
            // The eighth line of the lock file, written by our child, says ready.
            let lock = std::fs::read_to_string(data.join("postmaster.pid")).unwrap_or_default();
            let lines: Vec<_> = lock.lines().map(str::trim).collect();
            if lines.first() == Some(&server.id().to_string().as_str())
                && lines.get(7) == Some(&"ready")
            {
                return Ok(cluster);
            }
            if server.try_wait().map_err(text)?.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let said = std::fs::read_to_string(log).unwrap_or_default();
        Err(format!("our PostgreSQL server did not start: {said}"))
    }

    fn client(&self, name: &str) -> Process {
        let mut command = tool(name, &self.directory);
        command.arg("-h").arg(&self.directory).args([
            "-p",
            "5432",
            "-U",
            "postgres",
            "--no-password",
        ]);
        command
    }

    /// Only this cluster's own socket, port and user can be named here.
    async fn connect(&self, database: &str) -> Outcome<PgConnection> {
        let options = PgConnectOptions::new_without_pgpass()
            .socket(&self.directory)
            .port(5432)
            .username("postgres")
            .database(database);
        PgConnection::connect_with(&options).await.map_err(text)
    }

    /// Create one of our databases and bring it to this revision's schema.
    async fn database(&self, create: &'static str, name: &str) -> Outcome<PgConnection> {
        let mut admin = self.connect("postgres").await?;
        sqlx::raw_sql(create)
            .execute(&mut admin)
            .await
            .map_err(text)?;
        self.connect(name).await
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        if let Some(mut server) = self.server.take() {
            // Only ever our own child: never a process named by a file alone.
            if matches!(server.try_wait(), Ok(None)) {
                let stopped = complete(
                    tool("pg_ctl", &self.directory)
                        .arg("-D")
                        .arg(self.directory.join("data"))
                        .args(["-m", "immediate", "-w", "stop"]),
                );
                if stopped.is_err() {
                    let _ = server.kill();
                }
                let _ = server.wait();
            }
        }
        if let Err(error) = std::fs::remove_dir_all(&self.directory) {
            eprintln!(
                "probe: remove {} by hand: {error}",
                self.directory.display()
            );
        }
    }
}

async fn migrate(db: &mut PgConnection) -> Outcome<()> {
    stock::migrate(&mut *db).await.map_err(text)?;
    baskrel_orders_postgres::migrate(db).await.map_err(text)
}

fn shops(cases: &[Case]) -> impl Iterator<Item = Shop<'_>> {
    (1..)
        .zip(cases)
        .map(|(location, case)| Shop { case, location })
}

fn record_all(seen: &mut Seen, prefix: &str, from: Seen) -> Outcome<()> {
    for (key, value) in from {
        record(seen, format!("{prefix}{key}"), value)?;
    }
    Ok(())
}

/// Run every case on an empty store.
async fn seed(db: &mut PgConnection, cases: &[Case]) -> Outcome<Seen> {
    migrate(db).await?;
    let mut seen = Seen::new();
    for shop in shops(cases) {
        run_case(db, &shop, &mut seen).await?;
    }
    check(db, cases, &mut seen, nothing).await?;
    add_store_table(db).await?;
    observe_store_table(db, &mut seen).await?;
    let mut named = Seen::new();
    record_all(&mut named, "new-data/", seen)?;
    Ok(named)
}

/// Migrate a populated store with this revision and observe it.
async fn read(db: &mut PgConnection, cases: &[Case]) -> Outcome<Seen> {
    migrate(db).await?;
    let mut seen = Seen::new();
    observe_store_table(db, &mut seen).await?;
    check(db, cases, &mut seen, nothing).await?;
    let mut again = Seen::new();
    observe_store_table(db, &mut again).await?;
    record_all(&mut seen, "replayed/", again)?;
    let mut named = Seen::new();
    record_all(&mut named, "existing-data/", seen)?;
    Ok(named)
}

fn cases(files: &[String]) -> Outcome<Vec<Case>> {
    let mut names = BTreeSet::new();
    files
        .iter()
        .map(|file| {
            let bytes = std::fs::read(file).map_err(text)?;
            let case: Case = serde_json::from_slice(&bytes).map_err(|e| format!("{file}: {e}"))?;
            let ids: BTreeSet<_> = case.orders.iter().map(|o| o.id).collect();
            if !names.insert(case.name.clone())
                || case.name.is_empty()
                || case.name.contains('/')
                || ["replayed", "store-table"].contains(&case.name.as_str())
                || case.products.is_empty()
                || case.orders.is_empty()
                || ids.len() != case.orders.len()
                || ids.iter().any(|id| !(1..1_000_000).contains(id))
            {
                return Err(format!(
                    "{file}: a case needs a unique name, products and orders with unique ids"
                ));
            }
            Ok(case)
        })
        .collect()
}

async fn run(args: &[String]) -> Outcome<Seen> {
    let usage = "usage: probe old|new DUMP CASE_FILE...";
    let [mode, dump, files @ ..] = args else {
        return Err(usage.into());
    };
    // Settle every argument before anything is made or run.
    if !["old", "new"].contains(&mode.as_str()) {
        return Err(usage.into());
    }
    // These could reconfigure how the client talks to our own server.
    if std::env::vars_os().any(|(name, _)| name.to_string_lossy().starts_with("PG")) {
        return Err("PG* variables are set; run scripts/check-store.sh".into());
    }
    let cases = cases(files)?;
    if cases.is_empty() {
        return Err("no cases".into());
    }
    // `old` never overwrites a file, and `new` only reads one.
    let file = if mode == "old" {
        std::fs::File::create_new(dump)
    } else {
        std::fs::File::open(dump)
    }
    .map_err(|e| format!("{dump}: {e}"))?;
    if !file.metadata().map_err(text)?.is_file() {
        return Err(format!("{dump} is not a file"));
    }
    let cluster = Cluster::start().await?;
    let mut db = cluster
        .database("CREATE DATABASE upgrade", "upgrade")
        .await?;
    let mut seen;
    if mode == "old" {
        seen = seed(&mut db, &cases).await?;
        record_all(&mut seen, "", read(&mut db, &cases).await?)?;
        let mut command = cluster.client("pg_dump");
        command.args(["-Fc", "upgrade"]).stdout(file);
        let status = command.status().map_err(|e| format!("pg_dump: {e}"))?;
        if !status.success() {
            return Err("pg_dump could not save the store".into());
        }
    } else {
        // Standard input, so the path is never taken for an option or a server.
        let mut command = cluster.client("pg_restore");
        command
            .args(["--exit-on-error", "--dbname=upgrade"])
            .stdin(file);
        complete(&mut command)?;
        seen = read(&mut db, &cases).await?;
        let mut fresh = cluster.database("CREATE DATABASE fresh", "fresh").await?;
        record_all(&mut seen, "", seed(&mut fresh, &cases).await?)?;
    }
    Ok(seen)
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match run(&args).await {
        Ok(seen) => println!("{}", Value::Object(seen)),
        Err(error) => {
            eprintln!("probe: {error}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baskrel_store_check::{Versions, compare};

    /// Two shops, so that the second can reach into the first. The first is
    /// counted twice.
    fn two_shops() -> Vec<Case> {
        let case = |name: &str, corrections: Value| {
            serde_json::from_value(json!({
                "name": name,
                "products": [{"id": 1, "on_hand": 9, "prices": [{"min": 1, "price": 100}]}],
                "orders": [{"id": 1, "lines": [[1, 1]], "finish": "sold"}],
                "corrections": corrections,
            }))
            .unwrap()
        };
        let count = |on_hand| json!({"product": 1, "on_hand": on_hand, "reason": "shelf"});
        vec![
            case("first", json!([count(7), count(6)])),
            case("second", json!([])),
        ]
    }

    #[tokio::test]
    #[ignore = "needs PostgreSQL server tools; run through scripts/check-postgres.sh"]
    async fn every_attempt_is_kept_and_a_replay_reaching_another_shop_shows() {
        let cases = two_shops();
        let cluster = Cluster::start().await.unwrap();
        let mut db = cluster
            .database("CREATE DATABASE upgrade", "upgrade")
            .await
            .unwrap();
        // `record` refuses a second value, so reaching the end means that no
        // observation overwrote another.
        let seen = seed(&mut db, &cases).await.unwrap();
        for what in [
            "order/1/accept",
            "order/1/accept_replay",
            "order/1/replay",
            "order/1/reserve",
            "order/1/reserve_replay",
            "order/1/reserve_again",
            "order/1/finish",
            "order/1/finish_replay",
            "order/1/finish_again",
            "product/1/correction_1",
            "product/1/correction_1_replay",
            "product/1/correction_2",
            "product/1/correction_2_replay",
        ] {
            let key = format!("new-data/first/{what}");
            assert!(seen.contains_key(&key), "{key}");
        }
        assert_eq!(seen["new-data/first/product/1/correction_1"], 7000);
        assert_eq!(seen["new-data/first/product/1/correction_2"], 6000);
        // No retry changed anything, not even for a moment.
        let changed: Vec<_> = seen.keys().filter(|k| k.ends_with("_state")).collect();
        assert!(changed.is_empty(), "{changed:?}");

        // A retry of the first count which restores 7, then one of the second
        // which restores 6, ends where it began. Both must still show.
        let shop = shops(&cases).next().unwrap();
        let mut retried = Seen::new();
        for (number, on_hand) in [(1, 7000), (2, 6000)] {
            let what = format!("product/1/correction_{number}_again");
            retry(&mut db, &shop, &what, &mut retried, async |db| {
                let set = sqlx::query(
                    "UPDATE baskrel_inventory.balances SET on_hand=$1
                     WHERE location_id=1 AND variant_id=1",
                )
                .bind(on_hand)
                .execute(db)
                .await;
                outcome(set.map(|done| done.rows_affected()))
            })
            .await
            .unwrap();
        }
        let mut named = Seen::new();
        record_all(&mut named, "new-data/", retried).unwrap();
        let versions = Versions { old: "1", new: "2" };
        let (report, _) = compare(&named, &named, None, versions).unwrap();
        assert_eq!(report["ok"], false);
        let effects = report["replay_effects"].as_array().unwrap();
        assert_eq!(effects.len(), 2);
        for (effect, (number, from, to)) in effects.iter().zip([(1, 6000, 7000), (2, 7000, 6000)]) {
            assert_eq!(
                effect["observation"],
                format!("new-data/replayed/first/product/1/correction_{number}_again_state")
            );
            for (side, on_hand) in [("before", from), ("after", to)] {
                let rows = effect[side]["baskrel_inventory.balances"]
                    .as_array()
                    .unwrap();
                let balance: Value = serde_json::from_str(rows[0].as_str().unwrap()).unwrap();
                assert_eq!(balance["location_id"], 1);
                assert_eq!(balance["on_hand"], on_hand);
            }
        }

        // Replaying the second shop takes stock from the first.
        let mut seen = Seen::new();
        check(&mut db, &cases, &mut seen, async |db, shop| {
            if shop.location == 2 {
                sqlx::query(
                    "UPDATE baskrel_inventory.balances SET on_hand=on_hand-1000
                     WHERE location_id=1",
                )
                .execute(db)
                .await
                .map_err(text)?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let on_hand = |key: &str| seen[key]["on_hand"].as_i64().unwrap();
        assert_eq!(
            on_hand("first/product/1/stock") - on_hand("replayed/first/product/1/stock"),
            1000
        );
    }
}
