#!/usr/bin/env bash
# Prove that scripts/check-store-full-year.sh catches deliberate defects injected
# into a throwaway clone of CANDIDATE_REVISION.
# Usage: tools/store-check/full-year/prove.sh CANDIDATE_REVISION
set -euo pipefail

# Drop GIT_* variables so throwaway commits never target another repository.
while read -r name; do unset "$name"; done < <(compgen -e GIT_)
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd -P)
candidate=${1:?CANDIDATE_REVISION}
candidate=$(git -C "$root" rev-parse --verify "$candidate^{commit}")
scratch=$(mktemp -d /tmp/baskrel-fy-prove.XXXXXXXX)
mutants=()
cleanup() {
    for sha in ${mutants[@]+"${mutants[@]}"}; do
        rm -rf -- "$root/target/store-check-full-year/$sha"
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

run() { # expected-exit, then check arguments
    local want=$1 status=0
    shift
    "$root/scripts/check-store-full-year.sh" --repo "$clone" "$@" \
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

echo "control: clean HEAD vs HEAD with hostile env vars"
PGHOSTADDR=203.0.113.1 PGOPTIONS='-c nonsense=1' DATABASE_URL=postgres://nowhere \
    run 0 "$candidate" "$candidate"
python3 -I - "$scratch/report.json" <<'PY' || { cat "$scratch/stderr" "$scratch/report.json" >&2; echo "FAILED: control not clean" >&2; exit 1; }
import json, sys
report = json.load(open(sys.argv[1]))
assert report["ok"] is True, report
assert report["differences"] == [], report
assert report["replay_effects"] == [], report
print(f"control: {report['compared']} observations matched with zero differences and zero replay effects")
PY

echo "defect 1: tax truncates instead of rounding"
mutate tax-rounding crates/baskrel-tax/src/lib.rs \
    'let threshold = SCALE / 2 + i128::from(self.mode == Mode::Inclusive);' \
    'let threshold = SCALE;'
run 1 "$candidate" HEAD
differs new-data/boreal-pantry/backoffice/order/tax_minor
differs new-data/boreal-pantry/backoffice/order/gross_minor

echo "defect 2: replayed inventory capture mutates stock twice"
mutate replay-double-capture crates/baskrel-inventory-postgres/src/lib.rs \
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
run 1 "$candidate" HEAD
differs existing-data/replayed/boreal-pantry/backoffice/inventory/on_hand
run 1 HEAD HEAD
python3 -I - "$scratch/report.json" <<'PY' || { cat "$scratch/stderr" "$scratch/report.json" >&2; echo "FAILED: shared replay double-capture passed" >&2; exit 1; }
import json, sys
report = json.load(open(sys.argv[1]))
effects = {e["observation"] for e in report["replay_effects"]}
required = {
    "new-data/replayed/boreal-pantry/backoffice/inventory/on_hand",
    "new-data/replayed/boreal-pantry/inventory_capture_replay_state",
}
missing = required - effects
assert not missing, f"missing replay_effects: {sorted(missing)} (got {sorted(effects)})"
print("defect 2: shared replay effect caught:", sorted(required))
PY

echo "defect 3: mail worker skips consent check on marketing email"
mutate mail-skip-consent crates/baskrel-mail-postgres/src/worker.rs \
    '    let Some(consent_subject) = message.consent_subject.as_deref() else {
        return Ok(Some(OutcomeDecision::Suppressed {
            error_code: "missing_consent_subject".to_owned(),
        }));
    };' \
    '    let _ = (claimed, message, policy, consent, now_ms);
    if true {
        return Ok(None);
    }
    let Some(consent_subject) = message.consent_subject.as_deref() else {
        return Ok(Some(OutcomeDecision::Suppressed {
            error_code: "missing_consent_subject".to_owned(),
        }));
    };'
run 1 "$candidate" HEAD
differs new-data/boreal-pantry/marketing/unsubscribed/trigger_status
differs new-data/boreal-pantry/marketing/unsubscribed/delivered_by_transport

echo "defect 4: counter shortfall fails to protect reserved web stock"
mutate shortfall-unprotected crates/baskrel-inventory/src/backorder.rs \
    '    let found_delta = coverage.shortage;' \
    '    let found_delta = Quantity::from_thousandths(0, requested.unit);'
run 1 "$candidate" HEAD
differs new-data/boreal-pantry/pos/shift2/shortfall_web_on_hand
differs new-data/boreal-pantry/invariants

echo "All full-year defects were caught."
