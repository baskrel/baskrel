//! Opt in with scripts/bench-variant-search.sh. All latency units are microseconds.

#[test]
fn rejections_are_misses() {
    let ok = |us| Sample { us, outcome: "ok" };
    let mut control = Run::new(1, 0);
    control.checkout = vec![ok(1_000); 400];
    let mut mixed = control.clone();
    mixed.checkout = vec![ok(1_100); 380];
    mixed.checkout.extend([ok(1_200); 20]);
    for (class, n) in MIX.into_iter().enumerate() {
        mixed.search[class] = vec![ok(300_000); n * 10];
    }
    let busy = Sample {
        us: 1,
        outcome: "busy",
    };
    mixed.search[0][..4].fill(busy);
    mixed.search[3][0] = busy;
    assert!(qualifies(&control, &mixed));
    let mut starved = mixed.clone();
    starved.search[3][1] = busy;
    assert!(!qualifies(&control, &starved));
    mixed.search[0][4] = ok(300_001);
    assert!(!qualifies(&control, &mixed));
    mixed.search[0][4] = ok(300_000);
    mixed.search[3].pop();
    assert!(!qualifies(&control, &mixed));
    mixed.search[3].push(ok(300_000));
    mixed.checkout[0] = ok(1_101);
    assert!(!qualifies(&control, &mixed));
    mixed.checkout[0] = ok(1_100);
    mixed.checkout[390..].fill(ok(1_201));
    assert!(!qualifies(&control, &mixed));
    mixed.checkout[390..].fill(ok(1_200));
    mixed.checkout[1] = busy;
    assert!(!qualifies(&control, &mixed));
    mixed.checkout.remove(1);
    assert!(!qualifies(&control, &mixed));
    control.clients = 4;
    mixed.clients = 4;
    mixed.checkout = vec![ok(1_000); 380];
    assert!(qualifies(&control, &mixed));
    mixed.checkout.pop();
    assert!(!qualifies(&control, &mixed));
    mixed.checkout.push(ok(1_000));
    mixed.search[3].fill(busy);
    assert!(!qualifies(&control, &mixed));
}

#[test]
fn saturation_needs_an_in_window_success_in_every_class() {
    let mut control = Run::new(1, 4);
    let ok = Sample {
        outcome: "ok",
        us: 1_000,
    };
    control.checkout.push(ok);
    let mut mixed = control.clone();
    mixed.search = std::array::from_fn(|_| vec![ok]);
    mixed.search[3][0] = mixed.in_window(999_000, ok);
    assert!(qualifies(&control, &mixed));
    mixed.search[3][0] = mixed.in_window(999_001, ok);
    assert!(!qualifies(&control, &mixed));
    assert_eq!(mixed.search[3][0].outcome, "tail");
}

#[tokio::test]
async fn saturated_clients_record_local_misses_without_spinning() {
    let pool = SearchPool::new(PgPoolOptions::new().connect_lazy_with(Default::default()));
    pool.observe_cap(0);
    let start = Instant::now() - Duration::from_millis(900);
    let samples = tokio::task::LocalSet::new()
        .run_until(search_load(pool, start, &Run::new(1, 4), "pair"))
        .await;
    assert!((4..=4 * 101).contains(&samples.len()));
    assert!(
        samples
            .iter()
            .filter(|(_, _, sample)| sample.outcome == "busy")
            .count()
            >= 4
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn live_slots_count_only_granted_search_locks_across_workers() {
    let pool = PgPool::connect(&env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut pool.acquire().await.unwrap()).await.unwrap();
    let mut observer = pool.acquire().await.unwrap();
    let mut holders = Vec::new();
    for cap in [2, 8, 2] {
        policy(&pool, cap, 250).await;
        for i in 0..cap {
            let mut tx = pool.begin().await.unwrap();
            if i % 2 == 0 {
                sqlx::query("SET LOCAL application_name = 'variant-bench-search'")
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
            search(&mut tx, &SearchQuery::storefront_default(STORE), &EXT)
                .await
                .unwrap();
            holders.push(tx);
        }
        sqlx::query("SELECT pg_advisory_xact_lock(42, 1)")
            .execute(&mut **holders.first_mut().unwrap())
            .await
            .unwrap();
        assert_eq!(
            live_slots(&mut observer).await,
            (cap as i32, i64::from(cap), i64::from(cap / 2))
        );
        while let Some(tx) = holders.pop() {
            tx.rollback().await.unwrap();
        }
        assert_eq!(live_slots(&mut observer).await, (cap as i32, 0, 0));
    }
}

const MIX: [usize; 4] = [8, 4, 5, 3];

#[derive(Clone, Copy)]
struct Sample {
    us: u64,
    outcome: &'static str,
}
impl Sample {
    fn success(&self) -> bool {
        self.outcome == "ok"
    }
    fn timely(&self) -> bool {
        self.success() && self.us <= 300_000
    }
}

#[derive(Clone)]
struct Run {
    seconds: usize,
    clients: usize,
    checkout: Vec<Sample>,
    search: [Vec<Sample>; 4],
}

impl Run {
    fn new(seconds: usize, clients: usize) -> Self {
        Self {
            seconds,
            clients,
            checkout: Vec::new(),
            search: Default::default(),
        }
    }
    fn in_window(&self, offset: u64, mut sample: Sample) -> Sample {
        if self.clients != 0
            && sample.success()
            && offset + sample.us > self.seconds as u64 * 1_000_000
        {
            sample.outcome = "tail";
        }
        sample
    }
    fn completed(&self) -> usize {
        self.checkout.iter().filter(|s| s.success()).count()
    }
    fn failures(&self) -> usize {
        self.checkout
            .iter()
            .filter(|s| !matches!(s.outcome, "ok" | "tail"))
            .count()
    }
    fn sustainable(&self) -> bool {
        self.completed() > 0
            && (self.clients != 0
                || (self.completed() == self.seconds * 400 && self.failures() == 0))
    }
}
fn percentiles(samples: &[Sample]) -> [u64; 3] {
    let mut us: Vec<_> = samples
        .iter()
        .filter(|s| s.success())
        .map(|s| s.us)
        .collect();
    us.sort_unstable();
    [50, 95, 99].map(|pct| {
        if us.is_empty() {
            0
        } else {
            us[(us.len() * pct).div_ceil(100) - 1]
        }
    })
}
fn qualifies(control: &Run, mixed: &Run) -> bool {
    if !control.sustainable()
        || mixed.seconds != control.seconds
        || mixed.clients != control.clients
        || mixed.failures() > control.failures()
    {
        return false;
    }
    if mixed.clients != 0 {
        return mixed.completed() * 100 >= control.completed() * 95
            && mixed
                .search
                .iter()
                .all(|samples| samples.iter().any(Sample::timely));
    }
    let [_, p95, p99] = percentiles(&control.checkout);
    let [_, a, b] = percentiles(&mixed.checkout);
    mixed.sustainable()
        && a * 10 <= p95 * 11
        && b * 10 <= p99 * 12
        && mixed.search.iter().zip(MIX).all(|(samples, n)| {
            samples.len() == n * 10 * mixed.seconds
                && samples.iter().filter(|s| s.timely()).count() * 100 >= samples.len() * 95
        })
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn compare_paths() {
    let Ok(mode) = std::env::var("BASKREL_VARIANT_BENCH") else {
        return;
    };
    assert!(matches!(mode.as_str(), "smoke" | "full"));
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let suffix = url
        .strip_prefix("postgresql://postgres@localhost:5432/postgres?host=/tmp/baskrel-pg.")
        .unwrap();
    assert!(suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_alphanumeric()));
    let pool = PgPool::connect(&url).await.unwrap();
    let count: i64 = std::env::var("PRODUCTS").unwrap().parse().unwrap();
    if let Ok(epoch) = env::var("BENCH_PEER") {
        let readers = SearchPool::new(
            PgPoolOptions::new()
                .max_connections(8)
                .connect(&url)
                .await
                .unwrap(),
        );
        let seconds = env::var("BENCH_SECONDS")
            .unwrap()
            .parse::<usize>()
            .unwrap()
            .min(5);
        let start = Instant::now()
            + (UNIX_EPOCH + Duration::from_micros(epoch.parse().unwrap()))
                .duration_since(SystemTime::now())
                .unwrap();
        let samples = tokio::task::LocalSet::new()
            .run_until(search_load(readers, start, &Run::new(seconds, 8), "live"))
            .await;
        let mut peer = std::io::BufWriter::new(fs::File::create(output("peer.csv")).unwrap());
        for (class, offset, s) in samples {
            writeln!(peer, "{class},{offset},{},{}", s.us, s.outcome).unwrap();
        }
        return;
    }
    complexity(count);
    seed(&pool, count).await;
    let expected = verify(&pool, count).await;
    assert!(expected.iter().all(|n| *n > 0));
    tokio::task::LocalSet::new()
        .run_until(matrix(&pool, &url, count))
        .await;
}

use super::*;
use baskrel_catalog::choices::{Attribute, ChoiceError, Prepared, VariantChoice};
use baskrel_search::catalogue::{CatalogueQuery, Context, Mode, Projection, TextScope};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{Instant, sleep_until};

const EXT: ExtensionConfig = ExtensionConfig { schema: None };
const STORE: u64 = 94141;
const CLASSES: [&str; 4] = ["category", "shared", "filtered", "variant"];
fn context() -> Context {
    Context {
        store: STORE,
        channel: "web".into(),
        currency: *b"CAD",
    }
}

fn fixture(id: i64, generation: u64) -> Projection {
    projection_for_stock(id, generation, true)
}
fn projection_for_stock(id: i64, generation: u64, in_stock: bool) -> Projection {
    let shirt = id == 41;
    let seed = (id - 1000).rem_euclid(500) + 20;
    let n = if shirt {
        2
    } else {
        match (seed * 7) % 20 {
            0..=9 => 4,
            10..=15 => 8,
            16..=18 => 20,
            _ => 52,
        }
    };
    let colours = if shirt {
        vec!["red".into(), "blue".into()]
    } else {
        (0..(n + 4) / 6 + 1)
            .map(|i| format!("c{}", (i + seed * 13) % 30))
            .collect()
    };
    let sizes = if shirt {
        vec!["XL", "S", "M"]
    } else {
        vec!["XL", "S", "M", "L", "XS", "XXL"]
    };
    let attr = |key: &str, values| Attribute {
        key: key.into(),
        values,
        default: None,
        global: false,
    };
    let attrs = [
        attr("colour", colours.clone()),
        attr("size", sizes.iter().map(|s| s.to_string()).collect()),
    ];
    let shared = SearchDocument {
        store: STORE,
        doc_id: id as u64,
        revision: generation,
        sku: None,
        title: if shirt {
            "Shirt".into()
        } else {
            format!("Style{} Shirt", (seed * 17) % 25)
        },
        body: String::new(),
        visibility: Visibility::Public,
        availability: Availability::InStock,
        price_cents: None,
        currency: None,
        categories: if shirt {
            Default::default()
        } else {
            [format!("cat{}", (seed * 37 + seed / 40) % 40)].into()
        },
        tags: Default::default(),
        attributes: Default::default(),
        updated_at_ms: 1,
    };
    let mut docs = Vec::new();
    let mut choices = Vec::new();
    for k in 0..n {
        let variant = id * 100 + k + 1;
        let mut doc = shared.clone();
        doc.doc_id = variant as u64;
        if shirt && k == 0 {
            doc.updated_at_ms = generation as i64;
        }
        if shirt {
            doc.sku = Some(if k == 0 { "SHIRT" } else { "SHIRT-RED-XL" }.into())
        }
        doc.price_cents = Some(if shirt {
            1000
        } else {
            3000 + (seed * 137 + k * 311) % 5500
        });
        doc.currency = Some(*b"CAD");
        if k == 1 || k % 7 == 6 || (k == 0 && !in_stock) {
            doc.availability = Availability::OutOfStock
        }
        docs.push(doc);
        let i = (k - 1) as usize;
        let values = if k == 0 {
            Default::default()
        } else {
            [
                ("colour".into(), colours[i / 6].clone()),
                ("size".into(), sizes[i % 6].into()),
            ]
            .into()
        };
        choices.push(VariantChoice {
            variant_id: variant,
            values,
        });
    }
    let prepared = Prepared::new(id, &attrs, &choices).unwrap();
    Projection::from_catalogue(context(), generation, shared, docs, Some(&prepared)).unwrap()
}

async fn seed(pool: &PgPool, count: i64) {
    assert!(matches!(count, 1000 | 10000 | 100000));
    migrate(&mut pool.acquire().await.unwrap()).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql("CREATE TABLE bench_stock (available boolean NOT NULL); INSERT INTO bench_stock VALUES (true)")
        .execute(&mut *tx).await.unwrap();
    for id in std::iter::once(41).chain(1000..1500) {
        publish(&mut tx, &fixture(id, 1), Dictionary::Simple, &EXT)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    // Copy complete published rows in blocks. IDs are the only non-repeating inputs.
    for offset in (500..count).step_by(500) {
        let mut tx = pool.begin().await.unwrap();
        for query in [
            "INSERT INTO baskrel_search.product_generations
             SELECT store,channel,currency,product+$1,generation,withdrawn
             FROM baskrel_search.product_generations WHERE store=94141 AND channel='web' AND currency='CAD' AND product BETWEEN 1000 AND 1499",
            "INSERT INTO baskrel_search.product_revisions
             SELECT store,channel,currency,build,product+$1,generation,deleted
             FROM baskrel_search.product_revisions WHERE store=94141 AND channel='web' AND currency='CAD' AND build=1 AND product BETWEEN 1000 AND 1499",
            "INSERT INTO baskrel_search.products
             SELECT store,channel,currency,build,product+$1,generation,title,representative_variant+$1*100,
             sku,price_cents,availability,availability_buckets,attributes,categories,tags,updated_at_ms,
             dictionary,normalized_text,trigrams,search_vector
             FROM baskrel_search.products WHERE store=94141 AND channel='web' AND currency='CAD' AND build=1 AND product BETWEEN 1000 AND 1499",
            "INSERT INTO baskrel_search.offers
             SELECT store,channel,currency,build,product+$1,variant+$1*100,sku,title,price_cents,availability,
             updated_at_ms,attributes,choice_text,ordinary_text,ordinary_vector,normalized_text,trigrams,search_vector
             FROM baskrel_search.offers WHERE store=94141 AND channel='web' AND currency='CAD' AND build=1 AND product BETWEEN 1000 AND 1499",
            "INSERT INTO baskrel_search.offer_groups
             SELECT store,channel,currency,build,product+$1,variant+$1*100,ordinal,attributes
             FROM baskrel_search.offer_groups WHERE store=94141 AND channel='web' AND currency='CAD' AND build=1 AND product BETWEEN 1000 AND 1499"
        ] {
            sqlx::query(AssertSqlSafe(query)).bind(offset).execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    sqlx::raw_sql("VACUUM ANALYZE").execute(pool).await.unwrap();
    let sizes: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM baskrel_search.products WHERE product<>41),
        (SELECT count(*) FROM baskrel_search.offers WHERE product<>41)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(sizes, (count, count * 10));
}

fn request(class: usize, i: usize) -> CatalogueQuery {
    let mut q = CatalogueQuery::storefront(context());
    let seed = 20 + (i.wrapping_mul(0x9e3779b9) as u32 >> 8) as usize;
    let f = &mut q.query.facets;
    if class == 0 || class == 3 {
        f.categories.insert(format!("cat{}", seed % 40));
    }
    if class == 1 {
        q.text_scope = TextScope::Shared;
        q.query.text = Some(format!("style{}", seed % 25));
    }
    if class == 2 || class == 3 {
        f.attributes = [
            ("colour".into(), [format!("c{}", seed % 30)].into()),
            (
                "size".into(),
                [["M", "S", "L", "XS", "XXL", "XL"][seed % 6].into()].into(),
            ),
        ]
        .into();
        f.availability.insert(Availability::InStock);
        if class == 2 {
            f.currency = Some(*b"CAD");
            f.min_price_cents = Some(3500);
            f.max_price_cents = Some(7500);
        } else {
            q.mode = Mode::Variant;
        }
    }
    if class == 4 {
        q.query.text = Some("style20 M".into());
    }
    q
}

async fn policy(pool: &PgPool, cap: u32, ms: u32) {
    let mut tx = pool.begin().await.unwrap();
    let current = search_limits(&mut tx).await.unwrap();
    set_search_limits(&mut tx, current.revision, cap, ms)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}
fn output(name: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env::var("BENCH_DIR").unwrap()).join(name)
}

async fn verify(pool: &PgPool, count: i64) -> Vec<u64> {
    policy(pool, 2, 120_000).await;
    let mut plans = Vec::new();
    let mut totals = Vec::new();
    for (class, name) in CLASSES.iter().enumerate() {
        let q = request(class, 0);
        let mut answers = Vec::new();
        for summary in [false, true] {
            if summary && !q.uses_summary() {
                continue;
            }
            let mut tx = pool.begin().await.unwrap();
            let (result, plan) = limits::with_admission(&mut tx, None, None, async |tx| {
                let result = catalogue::search(tx, &q, &EXT, summary).await?;
                let mut sql = catalogue::statement(
                    QueryBuilder::new("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) "),
                    &q,
                    &EXT,
                    summary,
                )?;
                let plan: serde_json::Value = sql.build_query_scalar().fetch_one(&mut **tx).await?;
                Ok((result, plan))
            })
            .await
            .unwrap();
            tx.commit().await.unwrap();
            answers.push(result);
            plans.push(serde_json::json!({"class":name,"summary":summary,"plan":plan}));
        }
        if q.uses_summary() {
            assert_eq!(answers[0], answers[1]);
        }
        totals.push(answers[0].total);
    }
    fs::write(
        output(&format!("plans-{count}.json")),
        serde_json::to_vec(&plans).unwrap(),
    )
    .unwrap();
    eprintln!("verified grouped and summary cards, exact totals and buckets {totals:?}");
    policy(pool, 2, 250).await;
    totals
}
const SEQUENCE: [usize; 20] = [0, 2, 1, 0, 3, 2, 0, 1, 0, 2, 3, 0, 2, 1, 0, 3, 0, 2, 1, 0];

async fn search_load(
    pool: SearchPool,
    start: Instant,
    run: &Run,
    phase: &'static str,
) -> Vec<(usize, u64, Sample)> {
    let stop = start + Duration::from_secs(run.seconds as u64);
    let clients = run.clients;
    let forced = match phase {
        "general" => Some(4),
        "broad" => Some(5),
        _ => None,
    };
    let mut tasks = tokio::task::JoinSet::new();
    let next = std::rc::Rc::new(std::cell::Cell::new(0usize));
    for _ in 0..if clients == 0 { 16 } else { clients } {
        let pool = pool.clone();
        let next = next.clone();
        tasks.spawn_local(async move {
            let mut samples = Vec::new();
            sleep_until(start).await;
            loop {
                let i = next.get();
                if clients != 0 && Instant::now() >= stop {
                    break;
                }
                let arrival = if clients == 0 {
                    start + Duration::from_millis(i as u64 * 5)
                } else {
                    Instant::now()
                };
                if arrival >= stop {
                    break;
                }
                next.set(i + 1);
                if arrival > Instant::now() {
                    sleep_until(arrival).await;
                }
                let class = SEQUENCE[i % 20];
                let q = request(forced.unwrap_or(class), i);
                let outcome =
                    if arrival.elapsed() >= Duration::from_millis(300) || Instant::now() >= stop {
                        "unfinished"
                    } else {
                        match pool.catalogue(&q, &EXT).await {
                            Ok(_) => "ok",
                            Err(Error::Busy) => "busy",
                            Err(Error::Timeout) => "timeout",
                            Err(e) => {
                                if phase != "loss"
                                    && !samples
                                        .iter()
                                        .any(|s: &(usize, u64, Sample)| s.2.outcome == "error")
                                {
                                    eprintln!("search error {e:?}");
                                }
                                "error"
                            }
                        }
                    };
                samples.push((
                    class,
                    arrival.duration_since(start).as_micros() as u64,
                    Sample {
                        outcome,
                        us: arrival.elapsed().as_micros() as u64,
                    },
                ));
                // Model client turnaround after recording a refusal, outside request latency.
                if clients != 0 && outcome == "busy" {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
            samples
        });
    }
    let mut all = Vec::new();
    while let Some(task) = tasks.join_next().await {
        all.extend(task.unwrap());
    }
    all
}

fn append(name: &str) -> std::fs::File {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(output(name))
        .unwrap()
}

async fn counters(pool: &PgPool, id: &str, worker: u32, boundary: &str) {
    let postmaster = env::var("BENCH_POSTMASTER").unwrap();
    let raw = Command::new("ps")
        .args(["-axo", "pid=,ppid=,time="])
        .output()
        .unwrap();
    assert!(raw.status.success());
    let mut cpu = append("cpu.csv");
    for line in std::str::from_utf8(&raw.stdout).unwrap().lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() == 3
            && (fields[1] == postmaster
                || fields[0] == worker.to_string()
                || fields[0] == std::process::id().to_string())
        {
            writeln!(cpu, "{id},{boundary},{},{}", fields[0], fields[2]).unwrap();
        }
    }
    let counters:String=sqlx::query_scalar(
        "SELECT concat_ws(',',blks_read,blks_hit,temp_bytes,temp_files,blk_read_time,blk_write_time,
        pg_wal_lsn_diff(pg_current_wal_insert_lsn(),'0/0'),
        (SELECT sum(pg_indexes_size(relid)) FROM pg_stat_user_tables WHERE schemaname='baskrel_search'))
        FROM pg_stat_database WHERE datname=current_database()").fetch_one(pool).await.unwrap();
    writeln!(append("stats.csv"), "{id},{boundary},{counters}").unwrap();
}
struct Bench {
    db: PgPool,
    readers: SearchPool,
    count: i64,
    seconds: usize,
    pass: usize,
}

impl Bench {
    async fn measure(
        &mut self,
        phase: &'static str,
        route: &str,
        clients: usize,
        cap: u32,
        pair: usize,
    ) -> Run {
        self.pass += 1;
        let seconds = if phase == "pair" {
            self.seconds
        } else {
            self.seconds.min(5)
        };
        let id = format!(
            "{},{},{phase},{route},{clients},{cap},{pair},{seconds}",
            self.count, self.pass
        );
        eprintln!("running {id}");
        policy(&self.db, cap, 250).await;
        let mut run = Run::new(seconds, clients);
        let mut worker = Command::new(env::var("CHECKOUT_WORKER").unwrap())
            .args([
                "--load",
                &self.pass.to_string(),
                &seconds.to_string(),
                if clients == 0 { "400" } else { "0" },
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(worker.stdout.take().unwrap()).lines();
        let mut writer = worker.stdin.take().unwrap();
        assert_eq!(reader.next().unwrap().unwrap(), "ready");
        let mut pool = self.readers.clone();
        pool.grouped = route == "grouped";
        counters(&self.db, &id, worker.id(), "before").await;
        let epoch =
            SystemTime::now() + Duration::from_millis(if phase == "live" { 500 } else { 100 });
        let peer = (phase == "live").then(|| {
            Command::new(env::current_exe().unwrap())
                .args(["--ignored", "--exact", "benchmark::compare_paths"])
                .env(
                    "BENCH_PEER",
                    epoch
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_micros()
                        .to_string(),
                )
                .spawn()
                .unwrap()
        });
        writeln!(
            writer,
            "{}",
            epoch.duration_since(UNIX_EPOCH).unwrap().as_micros()
        )
        .unwrap();
        let start = Instant::now() + epoch.duration_since(SystemTime::now()).unwrap();
        let stop = start + Duration::from_secs(seconds as u64);
        let search = async {
            if route == "control" {
                sleep_until(stop).await;
                Vec::new()
            } else {
                search_load(pool, start, &run, phase).await
            }
        };
        let (mut search, updates, stress) = tokio::join!(
            search,
            maintenance(&self.db, start, stop),
            interfere(&self.db, start, stop, phase, &id)
        );
        if let Some(mut child) = peer {
            assert!(child.wait().unwrap().success());
            let data = fs::read_to_string(output("peer.csv")).unwrap();
            assert!(!data.is_empty());
            for line in data.lines() {
                let mut f = line.split(',');
                let class = f.next().unwrap().parse().unwrap();
                let offset = f.next().unwrap().parse().unwrap();
                let us = f.next().unwrap().parse().unwrap();
                let outcome = match f.next().unwrap() {
                    "ok" => "ok",
                    "busy" => "busy",
                    "timeout" => "timeout",
                    "unfinished" => "unfinished",
                    _ => "error",
                };
                search.push((class, offset, Sample { us, outcome }));
            }
        }
        writeln!(append("stress.csv"), "{id},{stress}").unwrap();
        assert_eq!(reader.next().unwrap().unwrap(), "done");
        let elapsed = start.elapsed().as_micros();
        counters(&self.db, &id, worker.id(), "after").await;
        writeln!(writer, "verify").unwrap();
        let checkout: Vec<(u64, u64, String, u64)> =
            serde_json::from_str(&reader.next().unwrap().unwrap()).unwrap();
        assert!(worker.wait().unwrap().success());
        let mut raw = std::io::BufWriter::new(append("samples.csv"));
        let classes = match phase {
            "general" => ["general"; 4],
            "broad" => ["broad"; 4],
            _ => CLASSES,
        };
        for (class, offset, s) in search {
            let s = run.in_window(offset, s);
            run.search[if matches!(phase, "general" | "broad") {
                0
            } else {
                class
            }]
            .push(s);
            writeln!(
                raw,
                "{id},{},{offset},{},{},0",
                classes[class], s.us, s.outcome
            )
            .unwrap();
        }
        let mut sales = 0;
        for (offset, us, outcome, cleanup) in checkout {
            let outcome = match outcome.as_str() {
                "ok" => {
                    sales += 1;
                    "ok"
                }
                "unfinished" => "unfinished",
                "error" => "error",
                _ => panic!(),
            };
            let sample = run.in_window(offset, Sample { outcome, us });
            run.checkout.push(sample);
            writeln!(
                raw,
                "{id},checkout,{offset},{us},{},{cleanup}",
                sample.outcome
            )
            .unwrap();
        }
        raw.flush().unwrap();
        let mut refreshed = 0;
        let mut updates = updates;
        loop {
            let last = refresh(&self.db).await;
            if last.0 == 0 {
                break;
            }
            updates.push(last);
        }
        let mut stats = append("updates.csv");
        for (count, lag, us) in updates {
            refreshed += count;
            writeln!(stats, "{id},{count},{lag},{us}").unwrap();
        }
        assert_eq!(refreshed, sales);
        if clients == 0 && route != "control" {
            for (samples, n) in run.search.iter().zip(MIX) {
                assert_eq!(samples.len(), seconds * 10 * n)
            }
        }
        if clients == 0 {
            assert_eq!(run.checkout.len(), seconds * 400)
        }
        if phase == "warm" && seconds == 1 {
            assert!(sales > 0 && run.search.iter().flatten().any(Sample::success));
        }
        for (class, samples) in classes
            .iter()
            .zip(&run.search)
            .chain([(&"checkout", &run.checkout)])
        {
            if samples.is_empty() && matches!(phase, "general" | "broad") {
                continue;
            }
            let [p50, p95, p99] = percentiles(samples);
            let count = |outcome: &str| samples.iter().filter(|s| s.outcome == outcome).count();
            let timely = samples.iter().filter(|s| s.timely()).count();
            writeln!(
                append("runs.csv"),
                "{id},{class},{elapsed},{},{},{timely},{},{},{},{},{},{p50},{p95},{p99}",
                samples.len(),
                count("ok"),
                count("busy"),
                count("timeout"),
                count("error"),
                count("unfinished"),
                count("tail")
            )
            .unwrap();
        }
        eprintln!(
            "{} checkouts, {} failures, p50/95/99 {:?} us",
            run.completed(),
            run.failures(),
            percentiles(&run.checkout)
        );
        run
    }
}

async fn refresh(pool: &PgPool) -> (usize, i64, u128) {
    let begin = Instant::now();
    let mut tx = pool.begin().await.unwrap();
    let (_, oldest) = freshness(&mut tx, &context()).await.unwrap();
    let work = claim(&mut tx, 1000).await.unwrap();
    let mut total = 0;
    for item in work {
        if item.product == 1000 {
            let available = sqlx::query_scalar("SELECT available FROM bench_stock")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            let p = projection_for_stock(1000, item.generation, available);
            finish(&mut tx, &item, &p, Dictionary::Simple, &EXT)
                .await
                .unwrap();
            continue;
        }
        assert_eq!(item.product, 41);
        total += item.events.len();
        let p = fixture(41, item.generation);
        // Even all prepared sessions together cannot exhaust the opening stock.
        let on_hand: i64 = sqlx::query_scalar(
            "SELECT on_hand FROM baskrel_inventory.balances WHERE variant_id=4101",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert!(on_hand > 240_000_000);
        finish(&mut tx, &item, &p, Dictionary::Simple, &EXT)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let lag = oldest.map_or(0, |ms| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
            - ms
    });
    (total, lag, begin.elapsed().as_micros())
}
async fn maintenance(db: &PgPool, start: Instant, stop: Instant) -> Vec<(usize, i64, u128)> {
    let mut updates = Vec::new();
    sleep_until(start).await;
    while Instant::now() < stop {
        updates.push(refresh(db).await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    updates
}
async fn matrix(db: &PgPool, url: &str, count: i64) {
    let seconds = env::var("BENCH_SECONDS").unwrap().parse().unwrap();
    let pairs = env::var("BENCH_PAIRS").unwrap().parse().unwrap();
    let smoke = seconds == 1;
    let options = url
        .parse::<sqlx::postgres::PgConnectOptions>()
        .unwrap()
        .application_name("variant-bench-search");
    let pool = PgPoolOptions::new()
        .max_connections(16)
        .min_connections(16)
        .connect_with(options)
        .await
        .unwrap();
    let mut bench = Bench {
        db: db.clone(),
        readers: SearchPool::new(pool),
        count,
        seconds,
        pass: 0,
    };
    bench.measure("cold", "summary", 0, 2, 0).await;
    bench.measure("warm", "grouped", 0, 2, 0).await;
    for pair in 1..=pairs {
        for &cap in if smoke { &[2][..] } else { &[1, 2, 4] } {
            for &clients in if smoke { &[0, 4][..] } else { &[0, 4, 16] } {
                let mut routes = ["control", "grouped", "summary"];
                if pair % 2 == 0 {
                    routes.reverse();
                }
                let mut runs = BTreeMap::new();
                for route in routes {
                    let run = bench.measure("pair", route, clients, cap, pair).await;
                    runs.insert(route, run);
                }
                let control = &runs["control"];
                for route in ["grouped", "summary"] {
                    writeln!(
                        append("pairs.csv"),
                        "{count},{route},{clients},{cap},{pair},{},{}",
                        control.sustainable(),
                        qualifies(control, &runs[route])
                    )
                    .unwrap();
                }
            }
        }
    }

    for (phase, clients) in [
        ("general", 4),
        ("broad", 4),
        ("overload", 16),
        ("live", 8),
        ("loss", 16),
        ("stock", 0),
        ("rebuild", 0),
    ] {
        bench.measure(phase, "summary", clients, 2, 0).await;
    }
}

fn complexity(count: i64) {
    let mut attrs = ["size", "colour", "fabric"].map(|key| Attribute {
        key: key.into(),
        values: (0..64).map(|i| i.to_string()).collect(),
        default: None,
        global: false,
    });
    let mut rows: Vec<_> = (0..4096)
        .map(|i| VariantChoice {
            variant_id: i + 1,
            values: [
                ("size".into(), (i / 64).to_string()),
                ("colour".into(), (i % 64).to_string()),
            ]
            .into(),
        })
        .collect();
    let start = Instant::now();
    assert_eq!(
        Prepared::new(41, &attrs[..2], &rows)
            .unwrap()
            .groups(4096)
            .len(),
        1
    );
    let accepted = start.elapsed().as_micros();
    rows.push(VariantChoice {
        variant_id: 4097,
        values: Default::default(),
    });
    assert_eq!(
        Prepared::new(41, &attrs[..2], &rows),
        Err(ChoiceError::TooComplex)
    );
    rows.pop();
    assert_eq!(
        Prepared::new(41, &attrs, &rows),
        Err(ChoiceError::TooComplex)
    );
    attrs[2].values = (0..128).map(|i| format!("{i:0128}")).collect();
    assert_eq!(
        Prepared::new(41, &attrs, &rows[..300]),
        Err(ChoiceError::TooComplex)
    );
    writeln!(
        append("complexity.csv"),
        "{count},{accepted},{}",
        start.elapsed().as_micros() - accepted
    )
    .unwrap();
}

async fn live_slots(observer: &mut PgConnection) -> (i32, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT max_concurrent FROM baskrel_search.search_limits),
                count(*), count(*) FILTER (WHERE application_name = 'variant-bench-search')
         FROM pg_locks LEFT JOIN pg_stat_activity USING (pid)
         WHERE locktype = 'advisory' AND granted AND mode = 'ExclusiveLock'
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
           AND classid = $1::int::oid AND objsubid = 2 AND objid > 0",
    )
    .bind(i32::from_be_bytes(*b"BSKL"))
    .fetch_one(observer)
    .await
    .unwrap()
}

async fn interfere(pool: &PgPool, start: Instant, stop: Instant, phase: &str, id: &str) -> usize {
    sleep_until(start).await;
    let third = (stop - start) / 3;
    match phase {
        "live" => {
            let mut observer = pool.acquire().await.unwrap();
            let mut slots = std::io::BufWriter::new(append("slots.csv"));
            // Sample between commits so a policy edit cannot race the lock snapshot.
            for (stage, end, edit) in [
                ("before", start + third, None),
                ("raised", start + third * 2, Some(8)),
                ("after", stop, Some(2)),
            ] {
                if let Some(cap) = edit {
                    policy(pool, cap, 250).await;
                }
                while Instant::now() < end {
                    let offset = start.elapsed().as_micros();
                    let (cap, granted, primary) = live_slots(&mut observer).await;
                    writeln!(slots, "{id},{stage},{offset},{cap},{granted},{primary}").unwrap();
                    sleep_until(end.min(Instant::now() + Duration::from_millis(5))).await;
                }
            }
            2
        }
        "loss" => {
            sleep_until(start + third).await;
            let killed: bool = sqlx::query_scalar(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                WHERE application_name='variant-bench-search' AND datname=current_database()
                ORDER BY (state='active') DESC LIMIT 1",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            assert!(killed);
            1
        }
        "stock" => {
            let mut count = 0;
            while Instant::now() < stop || count % 2 == 1 {
                let mut tx = pool.begin().await.unwrap();
                sqlx::query("UPDATE bench_stock SET available=NOT available")
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                enqueue(&mut tx, &context(), 1000, Change::Offer(100001))
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
                count += 1;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            count
        }
        "rebuild" => {
            let mut tx = pool.begin().await.unwrap();
            let build = begin_build(&mut tx, &context()).await.unwrap();
            tx.commit().await.unwrap();
            let mut staged = 0;
            let limit = env::var("PRODUCTS").unwrap().parse::<usize>().unwrap();
            while Instant::now() < stop && staged < limit {
                let id = 1000 + staged as u64;
                let mut tx = pool.begin().await.unwrap();
                let generation = lock_for_stage(&mut tx, &context(), build, id)
                    .await
                    .unwrap();
                stage(
                    &mut tx,
                    build,
                    &fixture(id as i64, generation),
                    Dictionary::Simple,
                    &EXT,
                )
                .await
                .unwrap();
                tx.commit().await.unwrap();
                staged += 1;
            }
            staged
        }
        _ => 0,
    }
}
