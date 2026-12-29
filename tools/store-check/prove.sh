#!/usr/bin/env bash
# Show that scripts/check-store.sh catches deliberate defects. Each one is
# committed to a throwaway clone of CANDIDATE and compared with OLD.
# Usage: tools/store-check/prove.sh OLD_REVISION CANDIDATE_REVISION
set -euo pipefail
# GIT_DIR and friends would aim the commits below at another repository.
while read -r name; do unset "$name"; done < <(compgen -e GIT_)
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
 "orders": [{"id": 1, "lines": [[1, 1]], "finish": "sold"}],
 "corrections": [{"product": 1, "on_hand": 7, "reason": "shelf"},
                 {"product": 1, "on_hand": 6, "reason": "shelf"}]}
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
# Hostile settings must not reach the check. check-store.sh drops them.
PGHOSTADDR=203.0.113.1 PGOPTIONS='-c nonsense=1' DATABASE_URL=postgres://nowhere \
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
stock_history_migration=$(
    git -C "$clone" grep -l 'CREATE OR REPLACE VIEW baskrel_inventory\.stock_history' \
        "$candidate" -- 'crates/baskrel-inventory-postgres/migrations/*.sql' \
    | sort | tail -n 1 | cut -d: -f2
)
if [[ -z $stock_history_migration ]]; then
    stock_history_migration=crates/baskrel-inventory-postgres/migrations/0005_counts.sql
fi
mutate correction-as-sale "$stock_history_migration" \
    'SELECT request_key,location_id,variant_id,kind,on_hand-expected AS delta' \
    "SELECT request_key,location_id,variant_id,'capture' AS kind,on_hand-expected AS delta"
run 1 "$old" HEAD
differs new-data/counter-shop/sales
grep -q '/stock: old' "$scratch/stderr" && { echo "FAILED: stock itself should not differ" >&2; exit 1; }

echo "replayed capture takes stock again, without saying so"
mutate replay-effect crates/baskrel-inventory-postgres/src/lib.rs \
    '        set_state(tx, key, next.state).await?;
    }
    Ok(next.state)' \
    '        set_state(tx, key, next.state).await?;
    }
    if claim.lease.state == State::Captured && next.state == State::Captured {
        sqlx::query("UPDATE baskrel_inventory.balances b SET on_hand=b.on_hand-1000 FROM baskrel_inventory.claim_lines l WHERE l.request_key=$1 AND b.location_id=l.location_id AND b.variant_id=l.variant_id")
            .bind(key).execute(&mut **tx).await?;
    }
    Ok(next.state)'
run 1 "$old" HEAD
differs existing-data/replayed/counter-shop/product/2/stock
grep -q 'existing-data/counter-shop/product/2/stock: old' "$scratch/stderr" &&
    { echo "FAILED: stock should only differ after the replay" >&2; exit 1; }

run 1 HEAD HEAD
python3 -I - "$scratch/report.json" <<'PY' || { echo "FAILED: a shared replay effect passed" >&2; exit 1; }
import json, sys
report = json.load(open(sys.argv[1]))
effects = [e["observation"] for e in report["replay_effects"]]
# Both sides seed an empty store alike, so only the replay check can object there.
same = not any(d["observation"].startswith("new-data/") for d in report["differences"])
sys.exit(not same or "new-data/replayed/counter-shop/product/2/stock" not in effects)
PY
grep -m1 'sending the orders again' "$scratch/stderr" | cut -c1-200

echo "a later shop's replay takes stock from an earlier shop"
mutate cross-shop crates/baskrel-inventory-postgres/src/lib.rs \
    '        set_state(tx, key, next.state).await?;
    }
    Ok(next.state)' \
    '        set_state(tx, key, next.state).await?;
    }
    if claim.lease.state == State::Captured && next.state == State::Captured {
        sqlx::query("UPDATE baskrel_inventory.balances SET on_hand=on_hand-1000 WHERE on_hand>=1000 AND location_id<(SELECT min(location_id) FROM baskrel_inventory.claim_lines WHERE request_key=$1)")
            .bind(key).execute(&mut **tx).await?;
    }
    Ok(next.state)'
# Nothing comes before the first shop, so only a later one can change it.
run 1 HEAD HEAD
python3 -I - "$scratch/report.json" <<'PY' || { cat "$scratch/stderr" >&2; echo "FAILED: a cross-shop replay effect passed" >&2; exit 1; }
import json, sys
report = json.load(open(sys.argv[1]))
effects = [e["observation"] for e in report["replay_effects"]]
sys.exit("new-data/replayed/counter-shop/product/2/stock" not in effects)
PY
grep -m1 'new-data/replayed/counter-shop/product/2/stock: sending' "$scratch/stderr" | cut -c1-200

echo "correction retries set old counts again, ending where they began"
mutate correction-retry crates/baskrel-inventory-postgres/src/counts.rs \
    '    Ok(Receipt {
        value: after - count.expected_on_hand,' \
    '    if replayed {
        set_stock(tx, count.on_hand).await?;
    }
    Ok(Receipt {
        value: after - count.expected_on_hand,'
run 1 HEAD HEAD
python3 -I - "$scratch/report.json" <<'PY' || { cat "$scratch/stderr" >&2; echo "FAILED: a restored retry effect passed" >&2; exit 1; }
import json, sys
report = json.load(open(sys.argv[1]))
effects = {e["observation"] for e in report["replay_effects"]}
shop = "new-data/replayed/added-by-store/"
caught = {shop + f"product/1/correction_{n}_again_state" for n in (1, 2)}
# The final stock is right, so only the comparison around each retry can object.
sys.exit(not caught <= effects or shop + "product/1/stock" in effects)
PY
grep -m1 'correction_1_again_state: sending' "$scratch/stderr" | cut -c1-200

echo "a reviewed change passes only with its exact values and upgrade note"
mutate reviewed crates/baskrel-tax/src/lib.rs \
    'let threshold = SCALE / 2 + i128::from(self.mode == Mode::Inclusive);' 'let threshold = SCALE;'
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$clone/Cargo.toml")
from=$(git -C "$clone" show "$old:Cargo.toml" | sed -n 's/^version = "\(.*\)"$/\1/p')
note=docs/upgrades/$version.json
write_note() { # status
    mkdir -p "$clone/docs/upgrades"
    added=$(git -C "$clone" diff --name-only --diff-filter=A "$old" -- 'crates/*/migrations/*')
    python3 -I - "$clone/$note" "$from" "$version" "$1" "$added" <<'PY'
import json, sys
path, source, version, status, added = sys.argv[1:]
migrations = [{"crate": p.split("/")[1], "file": p.split("/")[3], "effect": "Proof."}
              for p in added.split()]
areas = ("prices", "tax", "stock", "orders", "reports")
try:
    # Keep what the candidate already declares, as the release rules require.
    note = json.load(open(path))
except FileNotFoundError:
    note = {"schema": 1, "version": version, "from": source,
            "api": {"added": [], "changed": [], "removed": []},
            "behavior": {a: {"changed": False, "review": "Proof."} for a in areas},
            "config": "None.", "migrations": migrations,
            "rollback": {"safe_after_migration": False, "limits": "Restore a backup."},
            "actions": ["Do not ship this."]}
note["status"], note["summary"] = status, "Proof only: tax truncates."
for area in ("tax", "orders", "reports"):
    note["behavior"][area]["changed"] = True
json.dump(note, open(path, "w"))
PY
    commit "note $1"
}
write_note unreleased
run 1 "$old" HEAD
python3 -I - "$scratch/report.json" "$note" >"$scratch/expected.json" <<'PY'
import json, sys
report = json.load(open(sys.argv[1]))
def area(key):
    if key.endswith("/sales"):
        return "reports"
    return "tax" if key.endswith(("/quote", "/stored")) else "orders"
changes = [{"observation": d["observation"], "area": area(d["observation"]), "old": d["old"], "new": d["new"]}
           for d in report["differences"]]
print(json.dumps({"schema": 1, "note": sys.argv[2], "changes": changes}))
PY
run 0 --expected "$scratch/expected.json" "$old" HEAD
grep Compared "$scratch/stderr"
sed 's/"area": "reports"/"area": "stock"/' "$scratch/expected.json" >"$scratch/wrong-area.json"
run 2 --expected "$scratch/wrong-area.json" "$old" HEAD
write_note candidate
run 2 --expected "$scratch/expected.json" "$old" HEAD
grep 'candidate note' "$scratch/stderr"
echo "All defects were caught."
