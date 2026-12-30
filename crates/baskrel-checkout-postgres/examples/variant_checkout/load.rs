//! Separate, four-connection checkout driver for the private search benchmark.
use super::*;
use baskrel_inventory::{Action, State};
use baskrel_search::catalogue::Context;
use baskrel_search_postgres::{Change, enqueue};
use sqlx::Connection;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::time::{Instant, sleep_until};

pub(super) async fn run() -> Result<()> {
    let mode = std::env::var("BASKREL_VARIANT_BENCH")?;
    if !matches!(mode.as_str(), "smoke" | "full") {
        return Err("use scripts/bench-variant-search.sh".into());
    }
    let mut args = std::env::args().skip(2);
    let pass = args.next().ok_or("pass")?.parse::<i64>()?;
    if pass == 0 {
        setup(1_000_000_000).await?;
        return Ok(());
    }
    let seconds: usize = args.next().ok_or("seconds")?.parse()?;
    let rate: usize = args.next().ok_or("rate")?.parse()?;
    assert!((1..1000).contains(&pass) && (1..=60).contains(&seconds) && matches!(rate, 0 | 400));
    let pool = PgPool::connect(&private_url()?).await?;
    let mut db = pool.acquire().await?;
    // The previous pass has already reconciled every receipt, hold and line.
    // Give the planner a representative baseline of closed claims before each window.
    sqlx::raw_sql(
        "TRUNCATE example_receipts, baskrel_checkout.sessions,
        baskrel_orders.orders, baskrel_inventory.reservations CASCADE;
        INSERT INTO baskrel_inventory.reservations
          SELECT 'old-'||i,'web','released',2,1 FROM generate_series(1,5000) i;
        INSERT INTO baskrel_inventory.lines
          SELECT request_key,94141,4101,2000 FROM baskrel_inventory.reservations;
        ANALYZE baskrel_inventory.reservations; ANALYZE baskrel_inventory.lines",
    )
    .execute(&mut *db)
    .await?;
    let first = pass * 1_000_000;
    let (_, _, template) = prepare(&mut db, GUEST, first, shirts()).await?;
    let per_worker = seconds * if rate == 0 { 500 } else { rate / 4 };
    let mut clients = Vec::new();
    for worker in 0..4 {
        let mut db = pool.acquire().await?;
        let mut review = template.clone();
        clients.push(tokio::task::spawn_local(async move {
            let mut sessions = Vec::with_capacity(per_worker);
            for start in (0..per_worker).step_by(500) {
                let mut tx = db.begin().await.unwrap();
                for i in start..(start + 500).min(per_worker) {
                    let index = i * 4 + worker;
                    review.order_id = first + 1 + index as i64;
                    let key = Key::new(
                        STORE as i64,
                        "web.checkout",
                        &Sha256::digest(review.order_id.to_be_bytes()),
                    )
                    .unwrap();
                    let version =
                        session::create(&mut tx, &key, &serde_json::to_vec(&review).unwrap(), TTL)
                            .await
                            .unwrap();
                    sessions.push((key, version, index, review.order_id));
                }
                tx.commit().await.unwrap();
            }
            (db, review, sessions)
        }));
    }
    let mut ready = Vec::new();
    for client in clients {
        ready.push(client.await?)
    }
    println!("ready");
    let mut epoch = String::new();
    std::io::stdin().read_line(&mut epoch)?;
    let start = Instant::now()
        + (UNIX_EPOCH + Duration::from_micros(epoch.trim().parse()?))
            .duration_since(SystemTime::now())?;
    let stop = start + Duration::from_secs(seconds as u64);
    let mut workers = Vec::new();
    for (mut db, mut review, sessions) in ready {
        workers.push(tokio::task::spawn_local(async move {
            let ctx = Context {
                store: STORE,
                channel: "web".into(),
                currency: *b"CAD",
            };
            let mut samples = Vec::new();
            sleep_until(start).await;
            for (key, version, index, id) in sessions {
                let arrival =
                    if let Some(delay) = (index as u64 * 1_000_000).checked_div(rate as u64) {
                        let at = start + Duration::from_micros(delay);
                        if at > Instant::now() {
                            sleep_until(at).await;
                        }
                        at
                    } else {
                        if Instant::now() >= stop {
                            break;
                        }
                        Instant::now()
                    };
                let offset = arrival.duration_since(start).as_micros();
                // Never turn a stalled client into an unbounded post-window queue.
                if arrival.elapsed() > Duration::from_millis(300) || Instant::now() >= stop {
                    samples.push((offset, arrival.elapsed().as_micros(), "unfinished", 0));
                    continue;
                }
                review.order_id = id;
                let result: Result<()> = transaction(&mut db, async |tx| {
                    assert_eq!(checkout(tx, &key, version, &review).await?, id);
                    enqueue(tx, &ctx, 41, Change::Offer(4101)).await?;
                    Ok(())
                })
                .await;
                let us = arrival.elapsed().as_micros();
                if let Err(e) = result {
                    if !samples.iter().any(|s| s.2 == "error") {
                        eprintln!("checkout {id}: {e:?}")
                    }
                    samples.push((offset, us, "error", 0));
                    continue;
                }
                // Release only after COMMIT. Keep the claim for reconciliation and
                // charge each client's housekeeping to capacity, separate from latency.
                let cleanup = Instant::now();
                transaction(&mut db, async |tx| {
                    assert_eq!(
                        stock::transition(tx, &claim(id), Action::Release).await?,
                        State::Released
                    );
                    Ok::<_, stock::Error>(())
                })
                .await
                .unwrap();
                samples.push((offset, us, "ok", cleanup.elapsed().as_micros()));
            }
            assert!(
                rate != 0 || Instant::now() >= stop,
                "increase pre-created session count"
            );
            samples
        }));
    }
    let mut samples = Vec::new();
    for worker in workers {
        samples.extend(worker.await?)
    }
    println!("done");
    let mut ack = String::new();
    std::io::stdin().read_line(&mut ack)?;
    verify(
        &mut db,
        &template,
        samples.iter().filter(|s| s.2 == "ok").count() as i64,
    )
    .await?;
    println!("{}", serde_json::to_string(&samples)?);
    Ok(())
}

async fn verify(db: &mut PgConnection, expected: &ReviewedCheckout, count: i64) -> Result<()> {
    let (receipts, holds, lines, matched): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM example_receipts),
                (SELECT count(*) FROM baskrel_inventory.reservations),
                (SELECT count(*) FROM baskrel_inventory.lines), count(*)
         FROM example_receipts JOIN baskrel_orders.promise_claims USING (order_id)
         JOIN baskrel_inventory.reservations r USING (request_key)
         JOIN baskrel_inventory.lines l USING (request_key)
         JOIN baskrel_orders.line_choices c USING (order_id)
         JOIN baskrel_orders.line_promises p USING (order_id,revision,line_id)
         JOIN baskrel_orders.line_stock_components s
           ON (s.order_id,s.revision,s.line_id,s.variant_id,s.location_id)
             =(p.order_id,p.revision,p.line_id,p.variant_id,p.location_id)
         WHERE r.state='released' AND r.request_key='shirt-order-'||c.order_id
           AND (l.variant_id,l.location_id,l.quantity)=(4101,94141,2000)
           AND (p.variant_id,p.location_id,p.immediate,p.deferred)=(4101,94141,1000,0)
           AND s.quantity_thousandths=1000 AND c.revision=0
           AND ((c.line_id=10 AND c.purchase=$1) OR (c.line_id=11 AND c.purchase=$2))",
    )
    .bind(sqlx::types::Json(&expected.choices[&10]))
    .bind(sqlx::types::Json(&expected.choices[&11]))
    .fetch_one(&mut *db)
    .await?;
    assert_eq!(
        (receipts, holds, lines, matched),
        (count, count + 5000, count + 5000, 2 * count)
    );
    let stock = stock::availability(db, "web", &[stock_key(4101), stock_key(4102)])
        .await
        .map_err(adapter)?;
    assert_eq!(stock[&stock_key(4101)].available.thousandths, 1_000_000_000);
    assert_eq!(stock[&stock_key(4102)].available.thousandths, 0);
    Ok(())
}
