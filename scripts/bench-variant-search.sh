#!/usr/bin/env bash
# A new durable, socket-only disposable cluster at each scale.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
case "${1:-}" in
    smoke) scales=(1000); seconds=1; pairs=1 ;;
    short) scales=(1000 10000 100000); seconds=2; pairs=1 ;;
    full)  scales=(1000 10000 100000); seconds=60; pairs=3 ;;
    *) echo "usage: bash scripts/bench-variant-search.sh smoke|short|full" >&2; exit 2 ;;
esac
if ! command -v initdb >/dev/null; then
    if [[ -x /opt/homebrew/opt/postgresql@18/bin/initdb ]]; then
        export PATH="/opt/homebrew/opt/postgresql@18/bin:$PATH"
    else
        export PATH="$(pg_config --bindir):$PATH"
    fi
fi
while read -r name; do unset "$name"; done < <(compgen -e PG)
unset DATABASE_URL BASKREL_TEST_DATABASE_URL BASKREL_VARIANT_BENCH BENCH_PEER
export CARGO_TARGET_DIR="$PWD/target"
export BENCH_DIR="$PWD/target/variant-search" BENCH_SECONDS="$seconds" BENCH_PAIRS="$pairs"
export CHECKOUT_WORKER="$PWD/target/release/examples/variant_checkout"
cargo +stable build --locked --release -p baskrel-checkout-postgres --example variant_checkout
driver=(cargo +stable test --release --locked -p baskrel-search-postgres --lib benchmark::compare_paths)
"${driver[@]}" --no-run
if [[ -e "$BENCH_DIR" ]]; then
    previous=$(mktemp -d "$PWD/target/variant-search-previous.XXXXXXXX")
    mv "$BENCH_DIR" "$previous/"
    echo "Kept prior output in $previous/variant-search"
fi
mkdir -p "$BENCH_DIR"
key=products,pass,phase,route,clients,cap,pair,seconds
echo "$key,class,elapsed_us,scheduled,completed,within_300ms,busy,timeout,error,unfinished,tail,p50_us,p95_us,p99_us" >"$BENCH_DIR/runs.csv"
echo "$key,class,offset_us,latency_us,outcome,release_us" >"$BENCH_DIR/samples.csv"
echo "$key,boundary,pid,cpu" >"$BENCH_DIR/cpu.csv"
echo "$key,boundary,reads,hits,temp_bytes,temp_files,read_ms,write_ms,wal,index_bytes" >"$BENCH_DIR/stats.csv"
echo "$key,events,lag_ms,cost_us" >"$BENCH_DIR/updates.csv"
echo "$key,operations" >"$BENCH_DIR/stress.csv"
echo "$key,stage,offset_us,live_cap,granted,primary" >"$BENCH_DIR/slots.csv"
echo products,route,clients,cap,pair,sustainable,qualifies >"$BENCH_DIR/pairs.csv"
echo products,exact_us,rejections_us >"$BENCH_DIR/complexity.csv"
{
    git rev-parse HEAD
    rustc +stable --version
    uname -srm
    if [[ $(uname -s) == Darwin ]]; then
        sysctl machdep.cpu.brand_string hw.logicalcpu hw.memsize
    else
        grep -m1 'model name' /proc/cpuinfo || true
        getconf _NPROCESSORS_ONLN
        grep MemTotal /proc/meminfo || true
    fi
} >"$BENCH_DIR/host.txt"
export BASKREL_VARIANT_BENCH=smoke
if [[ "$1" == full ]]; then export BASKREL_VARIANT_BENCH=full; fi
isolated() {
    /usr/bin/env -i PATH="$PATH" HOME="$cluster" LC_ALL=C "$@"
}
cleanup() {
    if [[ -f "$cluster/data/postmaster.pid" ]]; then
        isolated pg_ctl -D "$cluster/data" -m fast -w stop || return 1
    fi
    rm -rf -- "$cluster"
}
for PRODUCTS in "${scales[@]}"; do
    export PRODUCTS
    cluster=$(mktemp -d /tmp/baskrel-pg.XXXXXXXX)
    trap cleanup EXIT
    isolated initdb -D "$cluster/data" -U postgres --no-locale -E UTF8 --auth-local=trust --auth-host=reject >/dev/null
    isolated pg_ctl -D "$cluster/data" -l "$cluster/server.log" -o "-k $cluster -h '' -p 5432 -c fsync=on -c synchronous_commit=on -c full_page_writes=on -c track_io_timing=on -c max_connections=100" -w start
    export BASKREL_TEST_DATABASE_URL="postgresql://postgres@localhost:5432/postgres?host=$cluster"
    export BENCH_POSTMASTER="$(head -1 "$cluster/data/postmaster.pid")"
    isolated psql -h "$cluster" -U postgres -d postgres -XAt -v ON_ERROR_STOP=1 \
        -c "SELECT name,setting,unit FROM pg_settings WHERE name IN
        ('server_version','shared_buffers','effective_cache_size','work_mem','jit','max_connections',
         'max_parallel_workers_per_gather','fsync','synchronous_commit','full_page_writes',
         'track_io_timing','checkpoint_timeout','max_wal_size','wal_sync_method') ORDER BY name" >"$BENCH_DIR/settings-$PRODUCTS.txt"
    "$CHECKOUT_WORKER" --load 0
    "${driver[@]}" -- --exact --ignored --nocapture
    cleanup
    trap - EXIT
done

python3 -I -B - "$BENCH_DIR" "$1" <<'PY'
import csv
import json
import statistics
import sys
from collections import defaultdict
from pathlib import Path

root = Path(sys.argv[1])
mode = sys.argv[2]

def rows(name):
    with (root / (name + ".csv")).open() as source:
        yield from csv.DictReader(source)

def key(row):
    return row["products"], row["pass"]

def seconds(clock):
    result = 0
    for part in clock.split(":"):
        result = result * 60 + float(part)
    return result

plans = {p.stem.split("-")[1]: json.loads(p.read_text()) for p in root.glob("plans-*.json")}
assert len(plans) == (1 if mode == "smoke" else 3)
(root / "plans.json").write_text(json.dumps(plans))
stats, cpu, updates = defaultdict(dict), defaultdict(dict), defaultdict(list)
for r in rows("stats"):
    stats[key(r)][r["boundary"]] = r
for r in rows("cpu"):
    cpu[key(r)].setdefault(r["boundary"], {})[r["pid"]] = seconds(r["cpu"])
for r in rows("updates"):
    updates[key(r)].append(r)

groups = defaultdict(list)
search_rates = defaultdict(list)
stalls = []
search_stalls = []
with (root / "metrics.csv").open("w") as out:
    report = csv.writer(out)
    fields = ["reads", "hits", "temp_bytes", "temp_files", "read_ms", "write_ms", "wal"]
    report.writerow(["products","pass","cpu_seconds",*fields,"index_bytes","max_lag_ms","median_refresh_us"])
    for k, values in stats.items():
        before, after = values["before"], values["after"]
        used = sum(v - cpu[k]["before"].get(pid, 0) for pid, v in cpu[k]["after"].items())
        delta = [round(float(after[f]) - float(before[f]), 3) for f in fields]
        lag = max(int(u["lag_ms"]) for u in updates[k])
        cost = [int(u["cost_us"]) for u in updates[k] if int(u["events"])]
        report.writerow([*k,round(used,3),*delta,after["index_bytes"],lag,statistics.median(cost) if cost else ""])

runs = list(rows("runs"))
with (root / "rates.csv").open("w") as out:
    report = csv.writer(out)
    report.writerow(["products","pass","class","completed_per_s","busy_pct","within_300ms_pct"])
    for r in runs:
        n = int(r["scheduled"])
        throughput = int(r["completed"]) / int(r["seconds"])
        if n:
            report.writerow([*key(r),r["class"],throughput,100*int(r["busy"])/n,100*int(r["within_300ms"])/n])
        group = r["products"], r["cap"], r["clients"], r["route"]
        if r["class"] != "checkout":
            if n and r["route"] != "control":
                timely = int(r["within_300ms"])
                if not timely:
                    search_stalls.append("/".join([*key(r), r["class"]]))
                if r["phase"] == "pair":
                    search_rates[(*group, r["class"])].append(100 * timely / n)
            continue
        if not throughput or int(r["error"]) or int(r["unfinished"]):
            stalls.append("/".join(key(r)))
        if r["phase"] == "pair":
            groups[group].append(r)

slots = defaultdict(list)
for r in rows("slots"):
    slots[r["products"], r["stage"]].append((int(r["live_cap"]), int(r["granted"]), int(r["primary"])))
live_ok = True
live_rows = []
for products in sorted(plans, key=int):
    for stage, cap in [("before", 2), ("raised", 8), ("after", 2)]:
        samples = slots[products, stage]
        peak = max((n for _, n, _ in samples), default=0)
        joint = max((n for _, n, primary in samples if 0 < primary < n), default=0)
        live_rows.append(f"|{products}|{stage}|{cap}|{len(samples)}|{peak}|{joint}|")
        if not peak or any(limit != cap or n > cap for limit, n, _ in samples) or (stage == "raised" and joint <= 4):
            live_ok = False

scores = list(rows("pairs"))
qualifying = []
for cap in ["1","2","4"]:
    mixed = [r for r in scores if r["cap"] == cap and r["route"] == "summary"]
    if mode == "full" and live_ok and len(mixed) == 27 and all(r["qualifies"] == "true" for r in mixed):
        qualifying.append(cap)

text = [
    f"# Variant search benchmark ({mode})", "",
    f"Highest qualifying summary cap for this workload is {qualifying[-1]}." if qualifying else
    "Rollout remains gated. No summary cap qualified across the full matrix." if mode == "full" else
    "Diagnostic windows only. Rollout remains gated pending a dedicated full run.",
    "", "Checkout passes with a failure, unfinished arrival or no completions (products/pass) — " + (", ".join(stalls) or "none"),
    "", "Scheduled search classes without a timely success (products/pass/class) — " + (", ".join(search_stalls) or "none"),
    "", "## Paired checkout results", "",
    "Means and population standard deviations across windows. See pairs.csv for the control and qualification checks per window. Both steady checkout runs must complete all 400 scheduled checkouts per second without failures. Each steady search class must complete at least 95% of its scheduled requests within 300 ms. Checkout p95 and p99 may rise at most 10% and 20% over control. Saturation requires at least 95% of control checkout throughput, no extra checkout failures and at least one successful search within 300 ms per class.", "",
    "|Products|Cap|Busy clients (0 steady)|Route|Windows|Checkout/s|p95 ms|p99 ms|",
    "|---:|---:|---:|---|---:|---:|---:|---:|"
]
def summary(xs):
    return f"{statistics.mean(xs):.2f} ± {statistics.pstdev(xs):.2f}"

for k, values in groups.items():
    rate = summary([int(v["completed"]) / int(v["seconds"]) for v in values])
    latency = [summary([int(v[name]) / 1000 for v in values]) for name in ("p95_us", "p99_us")]
    text.append("|" + "|".join([*k, str(len(values)), rate, *latency]) + "|")
text += [
    "", "## Paired search results", "",
    "Each window contributes its percentage of scheduled searches completed within 300 ms. The table gives the mean and population standard deviation in percentage points.", "",
    "|Products|Cap|Busy clients (0 steady)|Route|Class|Windows|Timely success (%)|",
    "|---:|---:|---:|---|---|---:|---:|"
]
for k, rates in search_rates.items():
    text.append("|" + "|".join([*k, str(len(rates)), summary(rates)]) + "|")
text += [
    "", "## Live search slots", "",
    "An independent connection samples granted PostgreSQL search locks between policy edits. The last column counts both processes together when each holds at least one slot. Peaks are lower bounds. See slots.csv for the observed cap, total and primary worker count.",
    "", "|Products|Stage|Expected cap|Samples|Peak slots|Peak with both workers|",
    "|---:|---|---:|---:|---:|---:|", *live_rows, "",
    "Both workers together exceeded four slots at cap eight at every scale tested. All samples respected the cap." if live_ok else
    "Rollout remains gated. Check for missing activity, unexpected limits, excess slots or no joint sample above four at cap eight.",
    "", "## Reading the evidence", "",
    "Seed 20. Each 500-product block repeats a 50/30/15/5% mix of 4/8/20/52 variants. The separate shirt checkout fixture adds one product and two variants. Steady arrivals are 400 checkouts/s and 200 searches/s (40% category, 20% shared text, 25% filtered products and 15% variants). Saturation uses four checkout clients and continuous search. Each cap and load shares a checkout-only control across both routes. Even pairs run in reverse.",
    "", "The first window has cold client statements. Database and OS caches may already be warm from seeding and parity checks. Each pass starts with 5,000 closed holds and fresh checkout sessions. The clients release each hold after commit. Throughput includes release work and checkout latency excludes it. The reader pool has 16 slots. Live policy stress adds eight clients in another process and changes the cap from 2 to 8 and back.",
    "", "runs.csv and rates.csv retain per-pass class counts, successful latency and rates. samples.csv holds raw arrivals and outcomes, including waits, misses and release cost. Under saturation, only successful searches and checkout commits finishing after the window are marked tail and excluded from successful counts. Late timeouts, refusals and errors keep their original outcomes. Steady work still waiting at the end or over 300 ms behind is unfinished. The stress.csv file counts live edits, killed benchmark connections, stock events and staged products. Plans and equality checks ran outside timing under a temporary 120 s statement budget. Timed traffic used 250 ms statements and a 300 ms search deadline.",
    "", "metrics.csv derives CPU seconds from process snapshots, database block and temporary-file counters, WAL bytes, search index bytes and refresh timings. Short windows can straddle PostgreSQL statistics flushes. CPU excludes processes that exited between snapshots and the extra live-change client. updates.csv records coalesced checkout events and oldest-event lag per maintenance batch. complexity.csv covers 4,096 exact rows and rejection by row, pair and byte limits.",
    "", "## Host and PostgreSQL settings", "", "```", (root / "host.txt").read_text().strip(),
    (root / "settings-1000.txt").read_text().strip(), "```"
]
(root / "report.md").write_text("\n".join(text)+"\n")
print(text[2], root / "report.md")
PY
