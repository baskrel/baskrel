#!/usr/bin/env bash
# Show that scripts/check-store.sh catches deliberate defects. Each one is
# committed to a throwaway clone of CANDIDATE and compared with OLD.
# Usage: tools/store-check/prove.sh OLD_REVISION CANDIDATE_REVISION
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)
old=${1:?OLD_REVISION} candidate=${2:?CANDIDATE_REVISION}
old=$(git -C "$root" rev-parse --verify "$old^{commit}")
candidate=$(git -C "$root" rev-parse --verify "$candidate^{commit}")
scratch=$(mktemp -d /tmp/baskrel-prove.XXXXXXXX)
mutants=()
cleanup() {
    # Throwaway commits are never compared again, so drop their build caches.
    for sha in ${mutants[@]+"${mutants[@]}"}; do
        rm -rf -- "$root/target/store-check/$sha"
    done
    rm -rf -- "$scratch"
}
trap cleanup EXIT
clone=$scratch/clone
git clone --quiet --no-checkout "$root" "$clone"

commit() {
    git -C "$clone" add -A
    git -C "$clone" -c user.name=prove -c user.email=prove@baskrel.invalid commit --quiet -m "test: $1"
    mutants+=("$(git -C "$clone" rev-parse HEAD)")
}

# A store's own case, added without editing Core.
mkdir "$scratch/cases"
cat >"$scratch/cases/store.json" <<'JSON'
{"name": "added-by-store",
 "products": [{"id": 1, "on_hand": 3, "tax_ppm": [130000], "prices": [{"min": 1, "price": 1999}]}],
 "orders": [{"id": 1, "lines": [[1, 1]], "finish": "sold"}]}
JSON

run() { # expected-exit, then check arguments
    local want=$1 status=0
    shift
    "$root/scripts/check-store.sh" --repo "$clone" --cases "$scratch/cases" "$@" \
        >"$scratch/report.json" 2>"$scratch/stderr" || status=$?
    if [[ $status != "$want" ]]; then
        cat "$scratch/stderr" "$scratch/report.json" >&2
        echo "FAILED: exit $status, wanted $want" >&2
        exit 1
    fi
}

differs() { # observation
    python3 -I - "$scratch/report.json" "$1" <<'PY' || { cat "$scratch/stderr" >&2; echo "FAILED: $1 not caught" >&2; exit 1; }
import json, sys
report = json.load(open(sys.argv[1]))
sys.exit(not any(d["observation"] == sys.argv[2] and not d["expected"] for d in report["differences"]))
PY
    grep -F "UNEXPECTED $1: old " "$scratch/stderr" | cut -c1-200
}

mutate() { # name file exact-old exact-new
    git -C "$clone" checkout --quiet --force "$candidate"
    python3 -I - "$clone/$2" "$3" "$4" <<'PY'
import sys
path, before, after = sys.argv[1:]
text = open(path).read()
assert text.count(before) == 1, f"mutation no longer applies to {path}"
open(path, "w").write(text.replace(before, after))
PY
    commit "$1"
}

git -C "$clone" checkout --quiet "$candidate"
run 0 "$old" "$candidate"
grep -q added-by-store "$scratch/stderr" && { echo "FAILED: unexpected difference" >&2; exit 1; }
echo "control: the unchanged candidate passes"

echo "wrong rounding: tax truncates instead of rounding"
mutate rounding crates/baskrel-tax/src/lib.rs \
    'let threshold = SCALE / 2 + i128::from(self.mode == Mode::Inclusive);' 'let threshold = SCALE;'
run 1 "$old" HEAD
differs new-data/counter-shop/order/1/quote
differs new-data/added-by-store/order/1/quote
differs existing-data/counter-shop/order/1/replay

echo "changed discount order: tax charged before the discount"
mutate discount-order crates/baskrel-tax/src/lib.rs \
    'raw::micros(basis, self.mode, rates)?' 'raw::micros(self.amount.clone(), self.mode, rates)?'
run 1 "$old" HEAD
differs new-data/counter-shop/order/1/quote
differs new-data/counter-shop/sales

echo "stock correction counted as a sale"
mutate correction-as-sale crates/baskrel-inventory-postgres/migrations/0005_counts.sql \
    'SELECT request_key,location_id,variant_id,kind,on_hand-expected AS delta' \
    "SELECT request_key,location_id,variant_id,'capture' AS kind,on_hand-expected AS delta"
run 1 "$old" HEAD
differs new-data/counter-shop/sales
grep -q '/stock: old' "$scratch/stderr" && { echo "FAILED: stock itself should not differ" >&2; exit 1; }

echo "a reviewed change passes only with its exact values and upgrade note"
mutate reviewed crates/baskrel-tax/src/lib.rs \
    'let threshold = SCALE / 2 + i128::from(self.mode == Mode::Inclusive);' 'let threshold = SCALE;'
mkdir -p "$clone/docs/upgrades"
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$clone/Cargo.toml")
from=$(git -C "$clone" show "$old:Cargo.toml" | sed -n 's/^version = "\(.*\)"$/\1/p')
printf '{"from":"%s","version":"%s","behavior":{"tax":{"changed":true}}}\n' "$from" "$version" \
    >"$clone/docs/upgrades/$version.json"
commit note
run 1 "$old" HEAD
python3 -I - "$scratch/report.json" "docs/upgrades/$version.json" >"$scratch/expected.json" <<'PY'
import json, sys
report = json.load(open(sys.argv[1]))
changes = [{"observation": d["observation"], "area": "tax", "old": d["old"], "new": d["new"]}
           for d in report["differences"]]
print(json.dumps({"schema": 1, "note": sys.argv[2], "changes": changes}))
PY
run 0 --expected "$scratch/expected.json" "$old" HEAD
tail -n 4 "$scratch/stderr" | grep Compared
echo "All defects were caught."
