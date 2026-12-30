//! A single-store host with synthetic identities. Run the ignored integration test with
//! RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-checkout-postgres --example variant_checkout.
//! The script runs the test harness. The separate main function accepts one saved-cart sale
//! and requires the same private test socket and a fresh disposable database.
//! Only scripts/bench-variant-search.sh uses the synthetic --load worker.

#[path = "variant_checkout/load.rs"]
mod load;

use baskrel_cart::{
    self as cart, Kind, Line, Promotion, Quote,
    selections::{Item, Items, Selection},
};
use baskrel_carts_postgres::{self as carts, Owner};
use baskrel_catalog_postgres as catalog;
use baskrel_checkout_postgres::{self as session, Key};
use baskrel_inventory_postgres as stock;
use baskrel_orders::{Order, Stamp};
use baskrel_orders_postgres::{self as orders, LineChoices, Promise, Purchase};
use baskrel_postgres::transaction;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use std::{error::Error, time::Duration};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Tx<'a> = Transaction<'a, Postgres>;
const STORE: u64 = 94141;
const TTL: Duration = Duration::from_secs(900);
static RATE: Rate = Rate {
    revision_id: 7,
    code: None,
    ppm: 50_000,
    compound: false,
};

fn adapter(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cad;

impl orders::Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

#[derive(Clone, Copy, Serialize)]
enum Buyer {
    Guest(i64),
    Member {
        account: i64,
        customer: i64,
        company: i64,
        membership: i64,
    },
}

impl Buyer {
    fn owner(self) -> Option<Owner> {
        match self {
            Self::Guest(_) => None,
            Self::Member {
                account,
                customer,
                company,
                membership,
            } => Some(Owner {
                store: STORE as i64,
                account,
                customer,
                company: Some(company),
                membership: Some(membership),
            }),
        }
    }

    fn actor(self) -> i64 {
        match self {
            Self::Guest(id) => id,
            Self::Member { account, .. } => account,
        }
    }
}

#[derive(Clone, Serialize, PartialEq)]
struct Terms {
    product: i64,
    title: String,
    sku: String,
    unit_minor: i64,
    tax_minor: i64,
    gross_minor: i64,
}

// Version 1 fixes CAD, web pickup, one location, line rounding and no promotions.
#[derive(Clone, Serialize)]
struct ReviewedCheckout {
    #[serde(skip)]
    bearer: [u8; 32],
    version: u8,
    buyer: Buyer,
    cart_revision: Option<i64>,
    order_id: i64,
    accepted_ms: i64,
    expires_ms: i64,
    items: Vec<Item>,
    tax_revision: i64,
    terms: Vec<Terms>,
    choices: LineChoices,
    // Immediate quantity by line. Any balance is an explicitly reviewed backorder.
    immediate: std::collections::BTreeMap<u64, i64>,
}

struct Sale {
    quote: Quote<Cad, i64>,
    terms: Vec<Terms>,
    choices: LineChoices,
}

async fn reprice(tx: &mut Tx<'_>, items: &[Item]) -> Result<Sale> {
    let reviewed = catalog::review_items(tx, STORE, items).await?;
    let each = baskrel_pricing::SellingUnit::new("each".to_string(), 1000, 1).map_err(adapter)?;
    let mut lines = Vec::new();
    let mut terms = Vec::new();
    for row in &reviewed {
        let variant = &row.variant;
        if variant.currency != *b"CAD"
            || variant.order_bounds()?.selling_unit() != &each
            || row.product.tax_class != "standard"
        {
            return Err("unsupported offer or conversion".into());
        }
        lines.push(Line {
            id: row.item.id,
            kind: Kind::Product {
                unit_price: Money::from_minor(variant.effective_price()?.minor, Cad).per(1),
                quantity: Quantity::from_thousandths(row.item.thousandths, 1),
                eligible: false,
            },
            treatment: Treatment::Taxable(std::slice::from_ref(&RATE)),
        });
    }
    let quote = cart::quote(&lines, Promotion::None, RoundAt::Line).map_err(adapter)?;
    // Plain and custom merchandise need explicit None. Shipping and fees have no entry.
    let mut choices: LineChoices = quote
        .lines
        .iter()
        .filter(|line| line.kind.capabilities().quantity_bearing)
        .map(|line| (line.id, None))
        .collect();
    for (row, line) in reviewed.into_iter().zip(&quote.lines) {
        let Kind::Product { unit_price, .. } = line.kind else {
            return Err("expected product".into());
        };
        terms.push(Terms {
            product: row.product.product_id,
            title: row.product.title,
            unit_minor: unit_price.price.minor,
            sku: row.variant.sku.clone(),
            tax_minor: line.assessment.tax.minor,
            gross_minor: line.assessment.gross.minor,
        });
        if let Some(selection) = row.item.selection {
            let display = row
                .keys
                .into_iter()
                .map(|key| {
                    let value = selection.values[&key].clone();
                    (key.clone(), key, value)
                })
                .collect();
            choices.insert(
                row.item.id,
                Some(Purchase {
                    variant: row.item.variant,
                    sku: row.variant.sku,
                    selection,
                    display,
                }),
            );
        }
    }
    Ok(Sale {
        quote,
        terms,
        choices,
    })
}

fn claim(id: i64) -> String {
    format!("shirt-order-{id}")
}

fn stock_key(variant: i64) -> stock::Key {
    stock::Key {
        location: STORE as i64,
        variant,
    }
}

impl ReviewedCheckout {
    fn promises(&self) -> Result<Vec<Promise>> {
        if self.immediate.len() != self.items.len() {
            return Err("incomplete split".into());
        }
        self.items
            .iter()
            .map(|item| {
                let now = *self.immediate.get(&item.id).ok_or("missing delivery")?;
                let later = item.thousandths.checked_sub(now).ok_or("invalid split")?;
                Ok(Promise {
                    line_id: item.id,
                    key: stock_key(item.variant),
                    now,
                    later,
                    obligation: (later > 0)
                        .then(|| format!("{}-{}", claim(self.order_id), item.id)),
                })
            })
            .collect()
    }
}

// The session revision sequence supplies a unique command ID independent of the order ID.
async fn receipt(
    tx: &mut Tx<'_>,
    owner: &[u8],
    expected: i64,
    payload: &[u8],
) -> Result<Option<i64>> {
    let saved: Option<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT order_id,payload FROM example_receipts WHERE owner=$1 AND command=$2",
    )
    .bind(owner)
    .bind(expected)
    .fetch_optional(&mut **tx)
    .await?;
    match saved {
        Some((id, original)) if original == payload => Ok(Some(id)),
        Some(_) => Err("different submission".into()),
        None => Ok(None),
    }
}

async fn authorized_owner(tx: &mut Tx<'_>, buyer: Buyer, bearer: [u8; 32]) -> Result<Vec<u8>> {
    let owner = serde_json::to_vec(&buyer)?;
    sqlx::query("SELECT 1 FROM example_logins WHERE token_hash=$1 AND owner=$2 FOR SHARE")
        .bind(Sha256::digest(bearer).as_slice())
        .bind(&owner)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or("unauthorized")?;
    Ok(owner)
}

async fn checkout(
    tx: &mut Tx<'_>,
    key: &Key,
    expected: i64,
    reviewed: &ReviewedCheckout,
) -> Result<i64> {
    let owner = authorized_owner(tx, reviewed.buyer, reviewed.bearer).await?;
    let payload = serde_json::to_vec(reviewed)?;
    if let Some(id) = receipt(tx, &owner, expected, &payload).await? {
        return Ok(id);
    }
    match session::lock(tx, key, expected).await {
        Ok(()) => (),
        Err(session::Error::Conflict) => {
            // A concurrent first attempt may have committed while we waited.
            return receipt(tx, &owner, expected, &payload)
                .await?
                .ok_or_else(|| "stale session".into());
        }
        Err(e) => return Err(adapter(e).into()),
    }
    let saved = session::load(tx, key)
        .await
        .map_err(adapter)?
        .ok_or("expired")?;
    if reviewed.version != 1 || saved.version != expected || saved.payload != payload {
        return Err("different review".into());
    }
    match (reviewed.buyer.owner(), reviewed.cart_revision) {
        (Some(owner), Some(revision)) => {
            let cart = carts::load_selected(tx, owner).await.map_err(adapter)?;
            if cart.revision != revision || cart.items.lines() != reviewed.items {
                return Err("cart changed".into());
            }
            // Consume only this revision. A racing edit or any later failure rolls this back.
            carts::replace_selected(
                tx,
                owner,
                revision,
                &Items::from_lines(&[]).map_err(adapter)?,
            )
            .await
            .map_err(adapter)?;
        }
        (None, None) => {
            Items::from_lines(&reviewed.items).map_err(adapter)?;
        }
        _ => return Err("wrong buyer scope".into()),
    }
    let sale = reprice(tx, &reviewed.items).await?;
    if sale.terms != reviewed.terms || reviewed.tax_revision != RATE.revision_id {
        return Err("review changed terms".into());
    }
    let id = reviewed.order_id;
    let stamp = Stamp {
        actor: reviewed.buyer.actor().try_into()?,
        at_ms: reviewed.accepted_ms,
    };
    let order = Order::new(sale.quote, stamp).map_err(adapter)?;
    // The locked session authenticated the original classifications. Revalidation above
    // checked every complete selection and SKU. Keep the display order the buyer saw.
    if !orders::accept_selected(
        tx,
        id,
        &orders::OrderMeta::for_store(1),
        &order,
        &reviewed.choices,
    )
    .await
    .map_err(adapter)?
    {
        return Err("order already exists without this receipt".into());
    }
    orders::reserve_reviewed(
        tx,
        id,
        &claim(id),
        "web",
        reviewed.expires_ms,
        &reviewed.promises()?,
    )
    .await
    .map_err(adapter)?;
    let now_ms: i64 = sqlx::query_scalar(
        "INSERT INTO example_receipts(owner,command,payload,order_id) VALUES($1,$2,$3,$4)
         RETURNING floor(extract(epoch FROM clock_timestamp())*1000)::bigint",
    )
    .bind(owner)
    .bind(expected)
    .bind(payload)
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    if now_ms >= reviewed.expires_ms {
        return Err("offer expired".into());
    }
    session::replace(tx, key, expected, &id.to_be_bytes(), TTL)
        .await
        .map_err(adapter)?;
    Ok(id)
}

// Disposable fixtures for the executable and its integration test.
const GUEST: Buyer = Buyer::Guest(91);
const MEMBER: Buyer = Buyer::Member {
    account: 92,
    customer: 93,
    company: 94,
    membership: 95,
};

fn variant(variant_id: i64, sku: &str, regular_price_minor: i64) -> catalog::VariantInput {
    catalog::VariantInput {
        variant_id,
        product_id: 41,
        sku: sku.into(),
        description: String::new(),
        currency: *b"CAD",
        regular_price_minor,
        sale_price_minor: None,
        shipping_class: "pickup".into(),
        selling_unit: "each".into(),
        step_thousandths: 1000,
        pieces_per_unit: 1,
        min_thousandths: 1000,
        max_thousandths: None,
        status: catalog::VariantStatus::Active,
    }
}

fn shirt(id: u64, size: &str) -> Item {
    Item {
        id,
        variant: if size == "XL" { 4102 } else { 4101 },
        thousandths: 1000,
        selection: Some(Selection {
            product: 41,
            revision: 1,
            values: [
                ("size".into(), size.into()),
                ("colour".into(), "red".into()),
            ]
            .into(),
        }),
    }
}

fn shirts() -> Vec<Item> {
    vec![shirt(10, "S"), shirt(11, "M")]
}

async fn seed(tx: &mut Tx<'_>, on_hand: i64) -> Result<()> {
    let product = catalog::ProductInput {
        product_id: 41,
        slug: "shirt".into(),
        title: "Shirt".into(),
        description: String::new(),
        short_description: String::new(),
        purchase_note: String::new(),
        status: catalog::ProductStatus::Published,
        tax_class: "standard".into(),
    };
    catalog::upsert_product(tx, STORE, &product, None, 9, 1000).await?;
    for variant in [
        variant(4101, "SHIRT", 1000),
        variant(4102, "SHIRT-RED-XL", 1000),
    ] {
        catalog::upsert_variant(tx, STORE, &variant, None, 9, 1000).await?;
    }
    let choices = catalog::VariantChoices {
        product_id: 41,
        attributes: vec![
            catalog::Attribute {
                key: "size".into(),
                values: vec!["S".into(), "M".into(), "XL".into()],
                default: Some("S".into()),
                global: false,
            },
            catalog::Attribute {
                key: "colour".into(),
                values: vec!["red".into(), "blue".into()],
                default: None,
                global: false,
            },
        ],
        variants: vec![
            catalog::VariantChoice {
                variant_id: 4101,
                values: Default::default(),
            },
            catalog::VariantChoice {
                variant_id: 4102,
                values: shirt(10, "XL").selection.unwrap().values,
            },
        ],
    };
    catalog::upsert_variant_choices(tx, STORE, &choices, None, 9, 1000).await?;
    stock::load_opening(
        tx,
        &[
            Quantity::from_thousandths(on_hand, stock_key(4101)),
            Quantity::from_thousandths(0, stock_key(4102)),
        ],
    )
    .await
    .map_err(adapter)?;
    for buyer in [GUEST, MEMBER] {
        sqlx::query("INSERT INTO example_logins(token_hash,owner) VALUES($1,$2)")
            .bind(Sha256::digest(token(buyer)).as_slice())
            .bind(serde_json::to_vec(&buyer)?)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

// Predictable test credentials only. Use separate random login and session secrets in a store.
fn token(buyer: Buyer) -> [u8; 32] {
    [buyer.actor() as u8; 32]
}

fn private_url() -> Result<String> {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL")?;
    let suffix = url
        .strip_prefix("postgresql://postgres@localhost:5432/postgres?host=/tmp/baskrel-pg.")
        .ok_or("run scripts/check-postgres.sh")?;
    if suffix.len() != 8 || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err("expected a private test socket".into());
    }
    Ok(url)
}

async fn setup(on_hand: i64) -> Result<PgPool> {
    let pool = PgPool::connect(&private_url()?).await?;
    carts::migrate(&pool).await?;
    let mut db = pool.acquire().await?;
    catalog::migrate(&mut db).await?;
    session::migrate(&mut db).await?;
    orders::migrate(&mut db).await?;
    stock::migrate(&mut db).await?;
    baskrel_payments_postgres::migrate(&mut db).await?;
    sqlx::raw_sql(
        "CREATE TABLE example_logins(token_hash bytea PRIMARY KEY, owner bytea NOT NULL);
        CREATE TABLE example_receipts(owner bytea, command bigint, payload bytea NOT NULL,
        order_id bigint NOT NULL UNIQUE, PRIMARY KEY(owner,command))",
    )
    .execute(&mut *db)
    .await?;
    transaction(&mut db, async |tx| seed(tx, on_hand).await).await?;
    Ok(pool)
}

async fn prepare(
    db: &mut PgConnection,
    buyer: Buyer,
    order_id: i64,
    items: Vec<Item>,
) -> Result<(Key, i64, ReviewedCheckout)> {
    let key = Key::new(
        STORE as i64,
        "web.checkout",
        &Sha256::digest(order_id.to_be_bytes()),
    )
    .map_err(adapter)?;
    let (version, review) = transaction(db, async |tx| {
        authorized_owner(tx, buyer, token(buyer)).await?;
        let cart_revision = if let Some(owner) = buyer.owner() {
            let cart = carts::load_selected(tx, owner).await.map_err(adapter)?;
            let lines = Items::from_lines(&items).map_err(adapter)?;
            Some(
                carts::replace_selected(tx, owner, cart.revision, &lines)
                    .await
                    .map_err(adapter)?
                    .revision,
            )
        } else {
            None
        };
        let accepted_ms: i64 =
            sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
                .fetch_one(&mut **tx)
                .await?;
        let sale = reprice(tx, &items).await?;
        let review = ReviewedCheckout {
            bearer: token(buyer),
            version: 1,
            buyer,
            cart_revision,
            order_id,
            accepted_ms,
            expires_ms: accepted_ms + 900_000,
            immediate: items.iter().map(|i| (i.id, i.thousandths)).collect(),
            tax_revision: RATE.revision_id,
            terms: sale.terms,
            choices: sale.choices,
            items,
        };
        let version = session::create(tx, &key, &serde_json::to_vec(&review)?, TTL)
            .await
            .map_err(adapter)?;
        Ok::<_, Box<dyn Error>>((version, review))
    })
    .await?;
    Ok((key, version, review))
}

async fn submit(
    db: &mut PgConnection,
    key: &Key,
    version: i64,
    review: &ReviewedCheckout,
) -> Result<i64> {
    transaction(db, async |tx| checkout(tx, key, version, review).await).await
}

#[cfg(test)]
async fn commit_when_blocked(mut writer: Tx<'_>, pid: i32) -> Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !sqlx::query_scalar::<_, bool>("SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))")
        .bind(pid)
        .fetch_one(&mut *writer)
        .await?
    {
        assert!(
            std::time::Instant::now() < deadline,
            "checkout did not wait for the writer"
        );
    }
    writer.commit().await?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--load") {
        return tokio::task::LocalSet::new().run_until(load::run()).await;
    }
    let pool = setup(6_000).await?;
    let mut db = pool.acquire().await?;
    let (key, version, review) = prepare(&mut db, MEMBER, 94100, shirts()).await?;
    let id = submit(&mut db, &key, version, &review).await?;
    println!("Order {id} accepted with S and M on one hold.");
    Ok(())
}

#[cfg(test)]
async fn counts(db: &mut PgConnection, id: i64) -> Result<(i64, i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT (SELECT count(*) FROM baskrel_orders.orders WHERE order_id=$1),
        (SELECT count(*) FROM baskrel_inventory.reservations WHERE request_key=$2),
        coalesce((SELECT quantity FROM baskrel_inventory.claim_lines WHERE request_key=$2),0)",
    )
    .bind(id)
    .bind(claim(id))
    .fetch_one(db)
    .await?)
}

// Same tax and line rounding as the orders adapter's two-line basket, two whole units here.
#[cfg(test)]
fn fixture_totals() -> cart::Totals<Cad> {
    let product = |id| Line {
        id,
        kind: Kind::Product {
            unit_price: Money::from_minor(1000, Cad).per(1),
            quantity: Quantity::from_thousandths(1000, 1),
            eligible: false,
        },
        treatment: Treatment::Taxable(std::slice::from_ref(&RATE)),
    };
    cart::quote(&[product(10), product(11)], Promotion::None, RoundAt::Line)
        .unwrap()
        .totals
}

#[cfg(test)]
use sqlx::Connection;

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn two_sizes_one_hold_and_an_exact_retry() -> Result<()> {
    let pool = setup(6_000).await?;
    let mut db = pool.acquire().await?;
    let mut sales = Vec::new();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *db)
        .await?;
    for (id, buyer) in [(94100, GUEST), (94102, MEMBER)] {
        let (key, version, review) = prepare(&mut db, buyer, id, shirts()).await?;
        if buyer.owner().is_some() {
            transaction(&mut db, async |tx| {
                let mut current = catalog::load_variant_choices(tx, STORE, 41).await?.unwrap();
                current.choices.attributes[0].default = Some("M".into());
                current.choices.attributes.reverse();
                catalog::upsert_variant_choices(
                    tx,
                    STORE,
                    &current.choices,
                    Some(current.revision),
                    9,
                    1500,
                )
                .await
            })
            .await?;
        }
        let mut wrong_login = review.clone();
        wrong_login.bearer = token(if buyer.owner().is_some() {
            GUEST
        } else {
            MEMBER
        });
        assert!(submit(&mut db, &key, version, &wrong_login).await.is_err());
        let mut winner = pool.begin().await?;
        let received_id = checkout(&mut winner, &key, version, &review).await?;
        let (retry, commit) = tokio::join!(
            submit(&mut db, &key, version, &review),
            commit_when_blocked(winner, pid)
        );
        commit?;
        assert_eq!((received_id, retry?), (id, id));
        assert!(submit(&mut db, &key, version, &wrong_login).await.is_err());
        let mut tx = db.begin().await?;
        let order = orders::load::<_, i64>(&mut tx, id, Cad)
            .await
            .map_err(adapter)?;
        let allocations = orders::load_stock_components(&mut tx, id, 0)
            .await
            .map_err(adapter)?;
        let history = orders::line_history(&mut tx, id, 0)
            .await
            .map_err(adapter)?;
        assert_eq!(
            history
                .iter()
                .map(|(_, _, p)| p.selection.values["size"].as_str())
                .collect::<Vec<_>>(),
            ["S", "M"]
        );
        assert_eq!(history[0].2.display[0].0, "size");
        let (orders, holds, held) = counts(&mut tx, id).await?;
        assert_eq!((orders, holds, held, allocations.len()), (1, 1, 2000, 2));
        assert_eq!(order.original().totals, fixture_totals());
        tx.commit().await?;
        sales.push((key, version, review));
    }
    let (key, version, stale) = prepare(&mut db, MEMBER, 94105, shirts()).await?;
    let (other, other_version, current) = prepare(&mut db, MEMBER, 94106, shirts()).await?;
    assert!(submit(&mut db, &key, version, &stale).await.is_err());
    assert!(
        submit(&mut db, &other, other_version, &stale)
            .await
            .is_err()
    );
    assert_eq!(current.cart_revision, stale.cart_revision.map(|r| r + 1));
    // A matching accepted order from another workflow has no checkout receipt.
    transaction(&mut db, async |tx| {
        let sale = reprice(tx, &current.items).await?;
        let order = Order::new(
            sale.quote,
            Stamp {
                actor: current.buyer.actor() as u64,
                at_ms: current.accepted_ms,
            },
        )
        .map_err(adapter)?;
        orders::accept_selected(
            tx,
            current.order_id,
            &orders::OrderMeta::for_store(1),
            &order,
            &current.choices,
        )
        .await
        .map_err(adapter)?;
        Ok::<_, Box<dyn Error>>(())
    })
    .await?;
    assert!(
        submit(&mut db, &other, other_version, &current)
            .await
            .is_err()
    );
    assert_eq!(counts(&mut db, current.order_id).await?, (1, 0, 0));

    let (key, version, xl) = prepare(&mut db, GUEST, 94103, vec![shirt(10, "XL")]).await?;
    assert!(submit(&mut db, &key, version, &xl).await.is_err());
    assert_eq!(counts(&mut db, 94103).await?, (0, 0, 0));
    let available = stock::availability(&mut db, "web", &[stock_key(4101), stock_key(4102)])
        .await
        .map_err(adapter)?;
    assert!(available[&stock_key(4101)].available.thousandths > 0);
    assert_eq!(available[&stock_key(4102)].available.thousandths, 0);
    let (key, version, failed) = prepare(&mut db, GUEST, 94104, shirts()).await?;
    let failure: Result<()> = transaction(&mut db, async |tx| {
        checkout(tx, &key, version, &failed).await?;
        Err("after reservation".into())
    })
    .await;
    assert_eq!(failure.unwrap_err().to_string(), "after reservation");
    assert_eq!(counts(&mut db, 94104).await?, (0, 0, 0));

    let mut writer = pool.begin().await?;
    catalog::upsert_variant(
        &mut writer,
        STORE,
        &variant(4101, "SHIRT", 1500),
        Some(1),
        9,
        2000,
    )
    .await?;
    let (repriced, commit) = tokio::join!(
        submit(&mut db, &key, version, &failed),
        commit_when_blocked(writer, pid)
    );
    commit?;
    assert!(repriced.is_err());
    transaction(&mut db, async |tx| {
        catalog::upsert_variant(tx, STORE, &variant(4101, "NEW", 1500), Some(2), 9, 3000).await
    })
    .await?;
    check_mixed_delivery(&mut db).await?;
    transaction(&mut db, async |tx| complete(tx, 94102).await).await?;
    for replayed in [false, true] {
        let returned = transaction(&mut db, async |tx| return_medium(tx, 94102).await).await?;
        assert_eq!(returned.replayed, replayed);
    }
    let mut tx = db.begin().await?;
    let after = orders::load::<_, i64>(&mut tx, 94102, Cad)
        .await
        .map_err(adapter)?;
    let receipt = orders::line_history(&mut tx, 94102, 3)
        .await
        .map_err(adapter)?;
    assert_eq!(
        (
            receipt[1].1,
            receipt[1].2.sku.as_str(),
            receipt[1].2.selection.values["size"].as_str()
        ),
        (11, "SHIRT", "M")
    );
    assert_eq!(after.remaining(10).map_err(adapter)?.thousandths, 1000);
    assert_eq!(after.remaining(11).map_err(adapter)?.thousandths, 0);
    assert_eq!(after.totals().gross.minor, 1050);
    tx.commit().await?;
    for (key, version, mut review) in sales {
        let outcome = session::load(&mut db, &key)
            .await
            .map_err(adapter)?
            .unwrap();
        session::remove(&mut db, &key, outcome.version)
            .await
            .map_err(adapter)?;
        let retry_id = submit(&mut db, &key, version, &review).await?;
        assert_eq!(retry_id, review.order_id);
        let original = review.clone();
        let [small, medium] = &mut review.items[..] else {
            unreachable!()
        };
        std::mem::swap(&mut small.selection, &mut medium.selection);
        assert!(submit(&mut db, &key, version, &review).await.is_err());
        sqlx::query("DELETE FROM example_logins WHERE owner=$1")
            .bind(serde_json::to_vec(&original.buyer)?)
            .execute(&mut *db)
            .await?;
        assert!(submit(&mut db, &key, version, &original).await.is_err());
    }
    Ok(())
}

#[cfg(test)]
const NEEDS_FULFILMENT: &str = "requires individual fulfilment records";

#[cfg(test)]
async fn complete(tx: &mut Tx<'_>, id: i64) -> Result<()> {
    use baskrel_orders::{
        Action,
        payments::{Kind, Payment},
    };
    let order = orders::load::<_, i64>(tx, id, Cad).await.map_err(adapter)?;
    // A shared capture cannot prove which deferred items shipped. A mixed-delivery
    // host must check each obligation and fulfilment before completion or return.
    let promises = orders::load_promises(tx, id).await.map_err(adapter)?;
    if promises.is_empty() || promises.iter().any(|line| line.later != 0) {
        return Err(NEEDS_FULFILMENT.into());
    }
    let stamp = order.accepted();
    let payment = Action::Payment(Payment {
        id: id.try_into()?,
        kind: Kind::Capture,
        amount: order.totals().gross,
    });
    for (expected, action) in [payment, Action::Complete].into_iter().enumerate() {
        orders::apply(
            tx,
            id,
            Cad,
            orders::Command::<_, i64> {
                id: expected as i64 + 1,
                expected,
                stamp,
                action,
            },
        )
        .await
        .map_err(adapter)?;
    }
    stock::transition(tx, &claim(id), baskrel_inventory::Action::Capture)
        .await
        .map_err(adapter)?;
    Ok(())
}

#[cfg(test)]
async fn return_medium(tx: &mut Tx<'_>, id: i64) -> Result<orders::ReturnReceipt> {
    let order = orders::load::<_, i64>(tx, id, Cad).await.map_err(adapter)?;
    let medium = orders::load_promises(tx, id)
        .await
        .map_err(adapter)?
        .into_iter()
        .find(|p| p.line_id == 11 && p.later == 0)
        .ok_or("no immediate purchase")?;
    orders::return_line(
        tx,
        id,
        Cad,
        &claim(id),
        0,
        baskrel_inventory::ReturnDisposition::Restock,
        orders::Command {
            id: 3,
            expected: 2,
            stamp: order.accepted(),
            action: baskrel_orders::Action::Return {
                line_id: medium.line_id,
                quantity: Quantity::from_thousandths(medium.now, 1i64),
            },
        },
        |_, _| medium.key,
    )
    .await
    .map_err(|e| adapter(e).into())
}

#[cfg(test)]
async fn check_mixed_delivery(db: &mut PgConnection) -> Result<()> {
    // Two physical shirts remain. Review both S for pickup and the M for later.
    let mut items = shirts();
    items[0].thousandths = 2000;
    let (key, version, mut review) = prepare(db, GUEST, 94107, items).await?;
    assert!(submit(db, &key, version, &review).await.is_err());
    transaction(db, async |tx| {
        stock::set_backorder_allowed(tx, stock_key(4101), "web", true)
            .await
            .map_err(adapter)?;
        Ok::<_, Box<dyn Error>>(())
    })
    .await?;
    review.immediate.insert(11, 0);
    let revised = session::replace(db, &key, version, &serde_json::to_vec(&review)?, TTL)
        .await
        .map_err(adapter)?;
    let id = submit(db, &key, revised, &review).await?;
    assert_eq!(counts(db, id).await?, (1, 1, 2000));
    let failure = transaction(db, async |tx| complete(tx, id).await).await;
    assert_eq!(failure.unwrap_err().to_string(), NEEDS_FULFILMENT);
    review.immediate.insert(10, 1000);
    review.immediate.insert(11, 1000);
    assert!(submit(db, &key, revised, &review).await.is_err());

    // A fully deferred sale creates no hold, so inventory alone cannot enforce the offer deadline.
    let (key, version, mut expired) = prepare(db, GUEST, 94108, shirts()).await?;
    expired.immediate = [(10, 0), (11, 0)].into();
    expired.expires_ms = expired.accepted_ms;
    let revised = session::replace(db, &key, version, &serde_json::to_vec(&expired)?, TTL)
        .await
        .map_err(adapter)?;
    assert!(submit(db, &key, revised, &expired).await.is_err());
    Ok(())
}
