# Variant search alongside checkout · 30 December 2026

**No tested cap met the targets at all three scales.** This short diagnostic used shared hardware and one two-second window per condition. It cannot estimate variation across repeated trials or qualify a production cap. Run the [full comparison](../../../pages/reference/products/search.md#measure-search-alongside-checkout) on a dedicated host before rollout.

## Reproduce the diagnostic

Run `bash scripts/bench-variant-search.sh short` from the Core root. The [driver](../../../../crates/baskrel-search-postgres/src/benchmark.rs) and checkout code used here match `1268ae2`. The launcher recorded its parent `7d2799f` in `host.txt` while the performance commit was awaiting documentation review. Use `1268ae2` for reproduction.

- Shared Apple M4 Pro, 14 logical CPUs, 48 GiB RAM, Darwin 27.0.0 arm64, Rust 1.101.0, PostgreSQL 18.1 (Homebrew). Each scale used a fresh local cluster with 100 connections, 128 MiB shared buffers, 4 GiB effective cache size, 4 MiB work memory and two parallel workers per gather. JIT, I/O timing, fsync, full-page writes and synchronous commits were on. WAL used open_datasync, 1 GiB max WAL size and a 300 s checkpoint timeout.
- Seed 20. Repeated 500-product blocks with 4, 8, 20 or 52 variants in proportions 50%, 30%, 15% and 5%. The checkout fixture adds a separate product with two offers, one shared stock balance and a release transaction after each hold. A 16-connection search pool uses 250 ms per statement and a 300 ms total deadline.
- Steady load scheduled 400 checkouts and 200 searches per second. Searches split between category (40%), shared text (20%), filtered products (25%) and filtered variants (15%). Saturation used four checkout clients and four or sixteen search clients. Each saturated search client paused for 1 ms after a refusal. The initial client statements could see warm database caches.
- The [pass results](runs.csv) include all classes, checkout controls, grouped comparisons, normal routing (`summary`) and stress runs. Join [resource measurements](metrics.csv) on products and pass. Latency percentiles are in microseconds for successful work. CPU snapshots can miss brief processes and the extra live-policy client. Database counter flushes can cross short window boundaries. Original per-pass fields are preserved with LF line endings.

## Check the limits

For each scale and cap the [paired checks](pairs.csv) compare normal and forced grouped routing against the same checkout-only control. Steady trials (zero busy clients) require both checkout passes to complete every scheduled checkout without failures and limit p95 and p99 increases to 10% and 20%. Each search class must complete at least 95% within 300 ms. Saturation requires 95% of control checkout throughput, no extra failures and at least one in-window success within 300 ms per search class. Late successes count as tails under saturation.

The table shows which normal-route conditions passed individually. A cap needs all three conditions at every scale.

| Products | Cap 1 | Cap 2 | Cap 4 |
| ---: | --- | --- | --- |
| 1,000 | 4 clients | None | Steady |
| 10,000 | 4 and 16 clients | None | Steady |
| 100,000 | None | None | None |

At cap two compare passes 12 (control) and 14 (normal) for steady load. At 100,000 products, pass 14 delivered 20 category, 9 shared text, 20 filtered product and 10 variant results on time. The other 341 attempts were busy. For saturation divide pass 17 checkout completions by pass 15 (1,659 / 2,121) and pass 20 by pass 18 (1,677 / 1,882).

## Category plans at 100,000 products and 1,000,000 variants

These excerpts come from `plans-100000.json` for the same eligible request. The driver checked answers and ran `EXPLAIN (ANALYZE, BUFFERS)` outside the timed windows with a temporary 120 s statement budget. Each node shows average actual rows and total milliseconds per loop, plus shared buffer hits and reads. Parent counts include descendants. The excerpts omit build, withdrawal and function scans, result nodes and ProjectSet nodes. Individual plans cannot predict mixed throughput.

### Grouped offers

Execution time 341.495 ms.

```text
Node                                                                            Rows   Loops   Total ms    Hits   Reads
Append                                                                         55.00       1    339.856  128742   17960
  Nested Loop                                                               31400.00       1     80.352  128580   17960
    Gather                                                                  31400.00       1     55.197  128580   17960
      Nested Loop                                                           10466.67       3     75.802  128580   17960
        Hash Join                                                           10466.67       3     50.976    2978   17960
          Seq Scan on offer_groups                                         366667.67       3     32.452     375   17960
          Hash                                                                866.67       3      0.597    2603       0
            Bitmap Heap Scan on products                                     2600.00       1      1.576    2603       0
              Bitmap Index Scan on products_categories                       2601.00       1      0.164       3       0
        Index Scan using offers_store_channel_currency_build_variant_key        1.00   31400      0.002  125602       0
  Unique                                                                     2600.00       1    107.935  128580   17960
    Incremental Sort                                                        31400.00       1    107.167  128580   17960
      WindowAgg                                                             31400.00       1     99.943  128580   17960
        Sort                                                                31400.00       1     94.120  128580   17960
          CTE Scan                                                          31400.00       1     91.237  128580   17960
  Nested Loop                                                                  20.00       1    108.435  128742   17960
    Nested Loop                                                                20.00       1    108.425  128742   17960
      Nested Loop                                                              20.00       1    108.372  128660   17960
        Limit                                                                  20.00       1    108.301  128580   17960
          WindowAgg                                                            20.00       1    108.299  128580   17960
            Sort                                                               20.00       1    108.295  128580   17960
              CTE Scan                                                       2600.00       1    108.146  128580   17960
        Index Scan using offers_store_channel_currency_build_variant_key        1.00      20      0.003      80       0
      Index Scan using products_pkey                                            1.00      20      0.002      81       0
  Aggregate                                                                     1.00       1      0.178       0       0
    CTE Scan                                                                 2600.00       1      0.123       0       0
  Aggregate                                                                    34.00       1    231.194       0       0
    Sort                                                                   145800.00       1    217.598       0       0
      Nested Loop                                                          145800.00       1     79.707       0       0
        CTE Scan                                                            31400.00       1      1.998       0       0
        Append                                                                  4.64   31400      0.002       0       0
          Nested Loop                                                           2.64   31400      0.001       0       0
```

### Product summaries

Execution time 16.529 ms.

```text
Node                                                                            Rows   Loops   Total ms    Hits   Reads
Append                                                                         55.00       1     16.497    2685       0
  Nested Loop                                                                2600.00       1      1.753    2603       0
    Bitmap Heap Scan on products                                             2600.00       1      0.793    2603       0
      Bitmap Index Scan on products_categories                               2601.00       1      0.135       3       0
  Nested Loop                                                                  20.00       1      2.714    2685       0
    Nested Loop                                                                20.00       1      2.706    2685       0
      Limit                                                                    20.00       1      2.667    2603       0
        WindowAgg                                                              20.00       1      2.666    2603       0
          Sort                                                                 20.00       1      2.662    2603       0
            CTE Scan                                                         2600.00       1      2.307    2603       0
      Index Scan using products_pkey                                            1.00      20      0.002      81       0
  Aggregate                                                                     1.00       1      0.117       0       0
    CTE Scan                                                                 2600.00       1      0.063       0       0
  Aggregate                                                                    34.00       1     13.663       0       0
    Nested Loop                                                             32000.00       1      9.935       0       0
      CTE Scan                                                               2600.00       1      0.070       0       0
      Append                                                                   12.31    2600      0.003       0       0
        Nested Loop                                                             9.31    2600      0.002       0       0
```
