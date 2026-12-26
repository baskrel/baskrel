//! Identical store code, built against each compared revision. It uses only
//! interfaces of 0.43.0, except where `cfg(baskrel_counts)` says otherwise.
//! Arguments: `init|seed|read SOCKET_DIR DATABASE CASE_FILE...`. Prints one
//! JSON object of observations. `init` creates the database. `seed` runs the
//! cases on it. `read` migrates it with this revision, observes what is stored,
//! sends every command again and observes it once more.
use baskrel_cart::{Kind, Line, Promotion, Quote, SpendBasis, quote};
use baskrel_inventory::Action;
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_orders::{Order, Reason, Stamp};
use baskrel_orders_postgres::{Command, Currency, accept, cancel, load};
use baskrel_postgres::transaction;
use baskrel_pricing::{QuantitySchedule, QuantityTier, SellingUnit, Tier};
use baskrel_reports::{Cell, Column, Definition, Fact, Kind as ColumnKind, Schema};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity, Rounding};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{Connection, PgConnection, postgres::PgConnectOptions};
use std::collections::BTreeSet;
use std::time::{Duration, UNIX_EPOCH};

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

/// Accept, reserve and finish one order, exactly as the first time.
async fn submit(
    db: &mut PgConnection,
    shop: &Shop<'_>,
    purchase: &Purchase,
    order: &Order<Cad, i64>,
) -> Vec<(&'static str, Value)> {
    let (id, hold, demand) = (
        shop.order_id(purchase),
        shop.hold(purchase),
        shop.demand(purchase),
    );
    let accepted = transaction(db, async |tx| accept(tx, id, order).await).await;
    let reserved = transaction(db, async |tx| {
        stock::reserve(tx, &hold, "web", i64::MAX, &demand).await
    })
    .await;
    let mut results = vec![
        ("accept", outcome(accepted)),
        ("reserve", outcome(reserved)),
    ];
    let finished = match purchase.finish {
        Finish::Held => None,
        Finish::Sold => Some(outcome(
            transaction(db, async |tx| {
                stock::transition(tx, &hold, Action::Capture).await
            })
            .await,
        )),
        Finish::Cancelled => {
            let command = Command {
                id: 1,
                expected: 0,
                stamp: Stamp {
                    actor: 1,
                    at_ms: 2000,
                },
                action: baskrel_orders::Action::<Cad, i64>::Cancel(Reason::CustomerRequest),
            };
            Some(outcome(
                transaction(db, async |tx| cancel(tx, id, Cad, &hold, 0, command).await).await,
            ))
        }
    };
    results.extend(finished.map(|value| ("finish", value)));
    results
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
                seen.insert(format!("{prefix}/quote"), json!({"refused": error}));
                continue;
            }
        };
        seen.insert(format!("{prefix}/quote"), shown(order.original()));
        for suffix in ["", "_replay"] {
            for (what, value) in submit(db, shop, purchase, &order).await {
                seen.insert(format!("{prefix}/{what}{suffix}"), value);
            }
        }
    }
    for count in &shop.case.corrections {
        let key = shop.key(count.product);
        for attempt in ["correction", "correction_replay"] {
            let value = correct(db, shop, count).await;
            seen.insert(format!("{name}/product/{}/{attempt}", key.variant), value);
        }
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
async fn correct(db: &mut PgConnection, shop: &Shop<'_>, count: &Count) -> Value {
    let key = shop.key(count.product);
    let target = units(count.on_hand);
    #[cfg(baskrel_counts)]
    let result: Outcome<()> = {
        let request = format!("{}-count-{}", shop.case.name, count.product);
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
        seen.insert(format!("{name}/order/{}/stored", purchase.id), stored);
    }
    let keys: Vec<_> = shop.case.products.iter().map(|p| shop.key(p.id)).collect();
    let positions = stock::availability(db, "web", &keys).await.map_err(text)?;
    for (key, position) in &positions {
        seen.insert(
            format!("{name}/product/{}/stock", key.variant),
            json!({
                "on_hand": position.on_hand.thousandths,
                "held": position.held.thousandths,
                "available": position.available.thousandths,
            }),
        );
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
    seen.insert(format!("{name}/reservations"), json!(reservations));
    let order_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT order_id FROM baskrel_orders.orders
         WHERE order_id/1000000=$1 ORDER BY order_id",
    )
    .bind(shop.location)
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    seen.insert(format!("{name}/order_ids"), json!(order_ids));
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
    seen.insert(
        format!("{name}/sales"),
        json!({
            "orders": sold_orders,
            "gross": sold_gross,
            "units_by_product": table.rows,
            "totals": table.totals,
        }),
    );
    Ok(())
}

/// Send every stored command again. Nothing may be duplicated, so the caller
/// observes the orders, stock and sales once more afterwards.
async fn replay(db: &mut PgConnection, shop: &Shop<'_>, seen: &mut Seen) -> Outcome<()> {
    let name = &shop.case.name;
    for purchase in &shop.case.orders {
        let prefix = format!("{name}/order/{}", purchase.id);
        match order(shop.case, purchase) {
            Ok(order) => {
                for (what, value) in submit(db, shop, purchase, &order).await {
                    let what = if what == "accept" {
                        "replay".into()
                    } else {
                        format!("{what}_replay")
                    };
                    seen.insert(format!("{prefix}/{what}"), value);
                }
            }
            Err(error) => {
                seen.insert(format!("{prefix}/replay"), json!({"refused": error}));
            }
        }
        let copies: i64 =
            sqlx::query_scalar("SELECT count(*) FROM baskrel_orders.orders WHERE order_id=$1")
                .bind(shop.order_id(purchase))
                .fetch_one(&mut *db)
                .await
                .map_err(text)?;
        seen.insert(format!("{prefix}/copies"), json!(copies));
    }
    // A correction can only be retried where `correct` recorded it.
    #[cfg(baskrel_counts)]
    for count in &shop.case.corrections {
        let recorded: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM baskrel_inventory.counts
             WHERE location_id=$1 AND variant_id=$2 AND kind='correction')",
        )
        .bind(shop.location)
        .bind(count.product)
        .fetch_one(&mut *db)
        .await
        .map_err(text)?;
        if recorded {
            let value = correct(db, shop, count).await;
            if value.get("refused").is_some() {
                let key = format!("{name}/product/{}/correction_replay", count.product);
                seen.insert(key, value);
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
        seen.insert(
            format!("{name}/product/{}/oversell", key.variant),
            outcome(result),
        );
    }
    Ok(())
}

/// Observe, replay, then observe the same things again.
async fn check(db: &mut PgConnection, shop: &Shop<'_>, seen: &mut Seen) -> Outcome<()> {
    observe(db, shop, seen).await?;
    replay(db, shop, seen).await?;
    let mut again = Seen::new();
    observe(db, shop, &mut again).await?;
    seen.extend(
        again
            .into_iter()
            .map(|(key, value)| (format!("replayed/{key}"), value)),
    );
    oversell(db, shop, seen).await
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
    seen.insert("store-table/rows".into(), json!(rows));
    seen.insert("store-table/foreign_key".into(), json!(constraint));
    seen.insert("store-table/refuses_orphan".into(), json!(orphan.is_err()));
    Ok(())
}

/// Refuse to even connect unless the socket is a real socket in a private
/// directory named like the check script's, and no `PG*` variable could
/// redirect or reconfigure the connection.
fn guard(socket: &str) -> Outcome<()> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    if std::env::vars_os().any(|(name, _)| name.to_string_lossy().starts_with("PG")) {
        return Err("PG* variables are set; run scripts/check-store.sh".into());
    }
    let ours = socket
        .strip_prefix("/tmp/baskrel-check.")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric()));
    let refused = || "not a socket directory made by scripts/check-store.sh".to_owned();
    if !ours {
        return Err(refused());
    }
    // None of these may be a link, which could lead to another server or data.
    let found = |path: String| std::fs::symlink_metadata(path).map_err(|_| refused());
    let directory = found(socket.to_owned())?;
    if !directory.is_dir()
        || directory.permissions().mode() & 0o077 != 0
        || !found(format!("{socket}/data"))?.is_dir()
        || !found(format!("{socket}/.s.PGSQL.5432"))?
            .file_type()
            .is_socket()
    {
        return Err(refused());
    }
    Ok(())
}

/// `init` leaves this on each database it creates. It names the cluster.
fn marker(socket: &str) -> String {
    format!("baskrel-store-check {socket}")
}

/// A disposable cluster holds nothing but what this check put there: no other
/// role, no database without the marker and nothing in `postgres`.
async fn disposable(db: &mut PgConnection, socket: &str) -> Outcome<bool> {
    sqlx::query_scalar(
        "SELECT NOT EXISTS(
                SELECT FROM pg_roles WHERE rolname<>'postgres' AND NOT starts_with(rolname,'pg_'))
            AND NOT EXISTS(
                SELECT FROM pg_database
                WHERE datname NOT IN ('postgres','template0','template1')
                AND shobj_description(oid,'pg_database') IS DISTINCT FROM $1)",
    )
    .bind(marker(socket))
    .fetch_one(db)
    .await
    .map_err(text)
}

async fn empty(db: &mut PgConnection) -> Outcome<bool> {
    sqlx::query_scalar(
        "SELECT NOT EXISTS(
            SELECT FROM pg_namespace n
            WHERE NOT starts_with(n.nspname,'pg_')
            AND n.nspname NOT IN ('information_schema','public'))
         AND NOT EXISTS(
            SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
            WHERE n.nspname='public')",
    )
    .fetch_one(db)
    .await
    .map_err(text)
}

/// Refuse anything but the private cluster the check script just made.
async fn connect(socket: &str, database: &str) -> Outcome<PgConnection> {
    guard(socket)?;
    let options = PgConnectOptions::new_without_pgpass()
        .socket(socket)
        .port(5432)
        .username("postgres")
        .database(database);
    let mut db = PgConnection::connect_with(&options).await.map_err(text)?;
    let private: bool = sqlx::query_scalar(
        "SELECT inet_server_addr() IS NULL AND current_setting('listen_addresses')=''
             AND current_setting('data_directory')=$1",
    )
    .bind(format!("{socket}/data"))
    .fetch_one(&mut db)
    .await
    .map_err(text)?;
    if !private || !disposable(&mut db, socket).await? {
        return Err("not the disposable private cluster".into());
    }
    Ok(db)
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
    let [mode, socket, database, files @ ..] = args else {
        return Err("usage: probe init|seed|read SOCKET_DIR DATABASE CASE_FILE...".into());
    };
    // Settle every argument before anything connects or writes.
    if !["init", "seed", "read"].contains(&mode.as_str()) {
        return Err("the mode is init, seed or read".into());
    }
    if !["upgrade", "fresh"].contains(&database.as_str()) {
        return Err("the database is upgrade or fresh".into());
    }
    if mode == "init" {
        let mut db = connect(socket, "postgres").await?;
        if !empty(&mut db).await? {
            return Err("not the disposable private cluster".into());
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}")))
            .execute(&mut db)
            .await
            .map_err(text)?;
        // The guard allows no quote or other surprise into the socket path.
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "COMMENT ON DATABASE {database} IS '{}'",
            marker(socket)
        )))
        .execute(&mut db)
        .await
        .map_err(text)?;
        return Ok(Seen::new());
    }
    let cases = cases(files)?;
    if cases.is_empty() {
        return Err("no cases".into());
    }
    // The marker on this database was checked with the rest of the cluster.
    let mut db = connect(socket, database).await?;
    if mode == "seed" && !empty(&mut db).await? {
        return Err("seed needs an empty database".into());
    }
    stock::migrate(&mut db).await.map_err(text)?;
    baskrel_orders_postgres::migrate(&mut db)
        .await
        .map_err(text)?;
    let shops = || {
        (1..)
            .zip(&cases)
            .map(|(location, case)| Shop { case, location })
    };
    let mut seen = Seen::new();
    let prefix = match mode.as_str() {
        "seed" => {
            for shop in shops() {
                run_case(&mut db, &shop, &mut seen).await?;
                check(&mut db, &shop, &mut seen).await?;
            }
            add_store_table(&mut db).await?;
            observe_store_table(&mut db, &mut seen).await?;
            "new-data"
        }
        "read" => {
            for shop in shops() {
                check(&mut db, &shop, &mut seen).await?;
            }
            observe_store_table(&mut db, &mut seen).await?;
            "existing-data"
        }
        _ => return Err("the mode is seed or read".into()),
    };
    Ok(seen
        .into_iter()
        .map(|(key, value)| (format!("{prefix}/{key}"), value))
        .collect())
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
