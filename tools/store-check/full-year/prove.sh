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
python3 -I - "$scratch/report.json" <<'PY' || { cat "$scratch/stderr" "$scratch/report.json" >&2; echo "FAILED: tax-rounding not caught" >&2; exit 1; }
import json, sys
report = json.load(open(sys.argv[1]))
assert report["ok"] is False, report
violations = report.get("semantic_violations", [])
assert any("bo/order_payment" in v for v in violations) and any(
    "pos/shift1/tenders_exact_verified" in v for v in violations
), report
print("defect 1: caught via semantic verification:", [v for v in violations if "bo/order_payment" in v or "tenders_exact_verified" in v][:3])
PY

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
python3 -I - "$scratch/report.json" <<'PY' || { cat "$scratch/stderr" "$scratch/report.json" >&2; echo "FAILED: replay-double-capture not caught" >&2; exit 1; }
import json, sys
report = json.load(open(sys.argv[1]))
assert report["ok"] is False, report
violations = report.get("semantic_violations", [])
assert any("new: unexpected state summary new-data/boreal-pantry/inventory_capture_replay_state" in v for v in violations) and any(
    "new: unexpected state summary existing-data/boreal-pantry/inventory_capture_replay_state" in v for v in violations
), report
print("defect 2: caught via semantic verification:", [v for v in violations if "inventory_capture_replay_state" in v][:2])
PY
run 1 HEAD HEAD
python3 -I - "$scratch/report.json" <<'PY' || { cat "$scratch/stderr" "$scratch/report.json" >&2; echo "FAILED: shared replay double-capture passed" >&2; exit 1; }
import json, sys
report = json.load(open(sys.argv[1]))
assert report["ok"] is False, report
violations = report.get("semantic_violations", [])
required = [
    "old: unexpected state summary new-data/boreal-pantry/inventory_capture_replay_state",
    "new: unexpected state summary new-data/boreal-pantry/inventory_capture_replay_state",
    "old: unexpected state summary existing-data/boreal-pantry/inventory_capture_replay_state",
    "new: unexpected state summary existing-data/boreal-pantry/inventory_capture_replay_state",
]
missing = [r for r in required if not any(r in v for v in violations)]
assert not missing, f"missing semantic_violations: {missing} (got {violations})"
print("defect 2: shared replay effect caught via semantic verification:", required)
PY

echo "defect 3: mail worker skips consent check on marketing email"
mutate mail-skip-consent crates/baskrel-mail-postgres/src/worker.rs \
    '    let Some(consent_subject) = message.consent_subject.as_deref() else {
        return Ok(Some(OutcomeDecision::Suppressed {
            error_code: "missing_consent_subject".to_owned(),
        }));
    };' \
    '    if true {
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
python3 -I - "$scratch/report.json" <<'PY' || { cat "$scratch/stderr" "$scratch/report.json" >&2; echo "FAILED: shortfall-unprotected not caught" >&2; exit 1; }
import json, sys
report = json.load(open(sys.argv[1]))
assert report["ok"] is False, report
violations = report.get("semantic_violations", [])
assert any("new-data/boreal-pantry/invariants failed" in v for v in violations), report
print("defect 4: caught via semantic invariant failure:", [v for v in violations if "invariants failed" in v])
PY

echo "semantic proofs: complete baseline plus invariant, refusal, missing, null, auth_errors, redaction, sentinel, and effect failures"
probe_bin="$root/target/store-check-full-year/$candidate/debug/baskrel-store-full-year-probe"
[[ -x "$probe_bin" ]] || { echo "FAILED: missing candidate probe binary $probe_bin" >&2; exit 1; }
python3 -I - "$probe_bin" "$scratch" <<'PY'
import json, os, subprocess, sys
probe, scratch = sys.argv[1], sys.argv[2]

REQUIRED_TRUE_OBS = [
    "gift_cards/secret_audit_clean",
    "gift_cards/audit_preview_redacted",
    "backoffice/mail/invoice_chronology_valid",
    "backoffice/digests/mail_chronology_valid",
    "orders/bundle/return_deltas_verified",
    "orders/returns_credit/stock_deltas_verified",
    "pos/shift1/tenders_exact_verified",
    "pos/shift2/reconcile_non_variance_balanced",
    "pos/non_variance_all_days_balanced",
]

BOOL_TRUE = True
INSERTED_FALSE = {"inserted": False}
REPLAYED_TRUE = {"replayed": True}
MONTHLY_ORDER = {"replayed": True, "inserted": False}
APPLIED_FALSE = {"applied": False}
SEQ_ORDER = {"created": False, "replayed": True, "formatted": "ORD-000001"}
SEQ_INVOICE = {"created": False, "replayed": True, "formatted": "INV-000001"}
SEQ_CREDIT_NOTE = {"created": False, "replayed": True, "formatted": "CN-000001"}
INVARIANT_SUMMARY_FIELDS = [
    "balances_checked",
    "obligations_checked",
    "quotes_checked",
    "quote_lines_checked",
    "revisions_checked",
    "orders_checked",
    "secrets_checked",
    "mail_audit_rows_checked",
    "mail_outbox_rows_checked",
    "mail_attachments_checked",
    "sequence_counters_checked",
    "sequence_allocations_checked",
    "evidence_rows_checked",
    "z_close_rows_checked",
    "gift_cards_checked",
    "coupon_rules_checked",
    "effects_moneris_charges",
    "effects_mail_deliveries",
    "effects_analytics_events",
]
INVARIANT_SUMMARY = {field: 0 for field in INVARIANT_SUMMARY_FIELDS}
GC_ISSUE = {"replayed": True, "order_inserted": False, "balances_checked": True, "issued_count": 2}
EXPECTED_REJ = {"expected_rejection": "denied:Permission"}
MKT_ENQ = {
    "replayed": True,
    "outcome_kind": "enqueued_replay",
    "outcome_replayed": True,
}
ANN_CLEAN = {
    "replayed": True,
    "deleted": 0,
    "outcome_kind": "enqueued_replay",
    "outcome_replayed": True,
}
PAY_POLL = {
    "candidates": 0,
    "approved": 0,
    "declined": 0,
    "still_pending": 0,
    "errors": 0,
    "escalated": 0,
    "auth_candidates": 0,
    "auth_approved": 0,
    "auth_declined": 0,
    "auth_still_pending": 0,
    "auth_errors": 0,
    "auth_escalated": 0,
}
MAIL_ZERO = {
    "claimed": 0,
    "sent": 0,
    "suppressed": 0,
    "retried": 0,
    "dead_lettered": 0,
    "lease_lost": 0,
}
WEB_MAIL = MAIL_ZERO
BO_MAIL = MAIL_ZERO
CAP_REPLAY = {"state": "Captured", "replayed": True}

REQUIRED_AUTH_AUDIT_STEPS = {
    "pos/auth_replay_abort_2": "allowed",
    "pos/auth_replay_reclass_2": "allowed",
    "pos/auth_replay_variance_2": "allowed",
    "pos/auth_replay_return_single_3": "allowed",
    "pos/auth_replay_return_bundle_3": "allowed",
    "pos/auth_revoked_operator_denied": "denied:Permission",
}

REQUIRED_REPLAY_STEPS = {
    "web/order_accept_guest": INSERTED_FALSE,
    "web/order_reserve_guest": REPLAYED_TRUE,
    "web/order_guest_capture_request": REPLAYED_TRUE,
    "web/order_guest_reconcile": REPLAYED_TRUE,
    "web/order_guest_complete": REPLAYED_TRUE,
    "web/b2b_coupon_and_stock": REPLAYED_TRUE,
    "web/gift_card_issue": GC_ISSUE,
    "web/gift_card_issue_payment": REPLAYED_TRUE,
    "web/gift_card_issue_complete": REPLAYED_TRUE,
    "web/gift_card_mail_enqueue": REPLAYED_TRUE,
    "web/gift_card_multi_redeem": REPLAYED_TRUE,
    "web/over_capture_settled": REPLAYED_TRUE,
    "web/uncertain_capture_settled": REPLAYED_TRUE,
    "web/bundle_reserve": REPLAYED_TRUE,
    "web/order_return_bundle": REPLAYED_TRUE,
    "web/option_addon_reserve": REPLAYED_TRUE,
    "web/returns_credit_reserve": REPLAYED_TRUE,
    "web/order_returns_and_refund_settled": REPLAYED_TRUE,
    "web/backorder_deplete_reserve": REPLAYED_TRUE,
    "web/inventory_backorder_record": REPLAYED_TRUE,
    "web/marketing_abandoned_cart": MKT_ENQ,
    "web/marketing_winback": MKT_ENQ,
    "web/marketing_unsubscribed": MKT_ENQ,
    "web/marketing_anniversary_and_cleanup": ANN_CLEAN,
    "web/payments_poll_pending": PAY_POLL,
    "web/mail_process_outbox": WEB_MAIL,
    "web/forms_submit_retry": REPLAYED_TRUE,
    "bo/sequence_order": SEQ_ORDER,
    "bo/sequence_invoice": SEQ_INVOICE,
    "bo/sequence_credit_note": SEQ_CREDIT_NOTE,
    "bo/order_accept_and_notes": INSERTED_FALSE,
    "bo/inventory_adjust": REPLAYED_TRUE,
    "bo/order_reduce": REPLAYED_TRUE,
    "bo/order_payment": REPLAYED_TRUE,
    "bo/order_complete": REPLAYED_TRUE,
    "bo/mail_invoice_enqueue": REPLAYED_TRUE,
    "bo/monthly_order_04": MONTHLY_ORDER,
    "bo/monthly_order_05": MONTHLY_ORDER,
    "bo/monthly_order_07": MONTHLY_ORDER,
    "bo/monthly_order_08": MONTHLY_ORDER,
    "bo/monthly_order_09": MONTHLY_ORDER,
    "bo/monthly_order_10": MONTHLY_ORDER,
    "bo/digest_daily_2024-02-29": REPLAYED_TRUE,
    "bo/digest_weekly_2024-W09": REPLAYED_TRUE,
    "bo/digest_daily_2024-03-10": REPLAYED_TRUE,
    "bo/digest_daily_2024-11-03": REPLAYED_TRUE,
    "bo/digest_monthly_2024-01": REPLAYED_TRUE,
    "bo/digest_monthly_2024-02": REPLAYED_TRUE,
    "bo/digest_monthly_2024-03": REPLAYED_TRUE,
    "bo/digest_monthly_2024-04": REPLAYED_TRUE,
    "bo/digest_monthly_2024-05": REPLAYED_TRUE,
    "bo/digest_monthly_2024-06": REPLAYED_TRUE,
    "bo/digest_monthly_2024-07": REPLAYED_TRUE,
    "bo/digest_monthly_2024-08": REPLAYED_TRUE,
    "bo/digest_monthly_2024-09": REPLAYED_TRUE,
    "bo/digest_monthly_2024-10": REPLAYED_TRUE,
    "bo/digest_monthly_2024-11": REPLAYED_TRUE,
    "bo/digest_monthly_2024-12": REPLAYED_TRUE,
    "bo/digest_audit": REPLAYED_TRUE,
    "bo/mail_process_outbox": BO_MAIL,
    "pos/register_device": BOOL_TRUE,
    "pos/open_session_1": BOOL_TRUE,
    "pos/shift_1_start": BOOL_TRUE,
    "pos/cash_movement_1": BOOL_TRUE,
    "pos/shift1_main_sale": BOOL_TRUE,
    "pos/shift2_shortfall_sale": BOOL_TRUE,
    "pos/shift2_partial_leg1": BOOL_TRUE,
    "pos/shift2_partial_leg2": BOOL_TRUE,
    "pos/auth_replay_abort_2": REPLAYED_TRUE,
    "pos/auth_replay_reclass_2": REPLAYED_TRUE,
    "pos/auth_replay_variance_2": REPLAYED_TRUE,
    "pos/auth_replay_return_single_3": REPLAYED_TRUE,
    "pos/auth_replay_return_bundle_3": REPLAYED_TRUE,
    "pos/auth_revoked_operator_denied": EXPECTED_REJ,
    "pos/direct_replay_abort_2": REPLAYED_TRUE,
    "pos/direct_replay_reclass_2": APPLIED_FALSE,
    "pos/evidence_immutability": BOOL_TRUE,
    "pos/archive_z_close_conflict": BOOL_TRUE,
    "inventory_capture_replay": CAP_REPLAY,
}

def base():
    data = {}
    for prefix in [
        "new-data/boreal-pantry/",
        "new-data/replayed/boreal-pantry/",
        "existing-data/boreal-pantry/",
        "existing-data/replayed/boreal-pantry/",
    ]:
        data[f"{prefix}invariants"] = {"all_passed": True, "violations": [], "summary": dict(INVARIANT_SUMMARY)}
        for obs in REQUIRED_TRUE_OBS:
            data[f"{prefix}{obs}"] = True
    for base_p in ["new-data/boreal-pantry/", "existing-data/boreal-pantry/"]:
        data[f"{base_p}effects/replay_clean"] = True
        for step, val in REQUIRED_REPLAY_STEPS.items():
            data[f"{base_p}replay_results/{step}"] = val
        for step, outcome in REQUIRED_AUTH_AUDIT_STEPS.items():
            data[f"{base_p}auth_audit/{step}"] = {
                "audit_rows_appended": 1,
                "audit_outcome": outcome,
                "authority_clock_exact": True,
                "attempts_updated_exact": True,
            }
    return data

def check_case(name, obj, needle, forbidden=None):
    p = os.path.join(scratch, f"{name}.json")
    with open(p, "w") as f:
        json.dump(obj, f)
    res = subprocess.run([probe, "verify-report", p, p], capture_output=True, text=True)
    assert res.returncode == 1, f"{name}: expected exit 1, got {res.returncode}: {res.stdout} {res.stderr}"
    assert needle in res.stderr, f"{name}: missing {needle!r} in stderr: {res.stderr}"
    if forbidden:
        assert forbidden not in res.stdout and forbidden not in res.stderr, (
            f"{name}: sentinel leaked! stdout={res.stdout} stderr={res.stderr}"
        )
    print(f"semantic proof ({name}): exit 1 ({needle})")

clean_path = os.path.join(scratch, "semantic-clean.json")
with open(clean_path, "w") as f:
    json.dump(base(), f)
clean_res = subprocess.run([probe, "verify-report", clean_path, clean_path], capture_output=True, text=True)
assert clean_res.returncode == 0, f"semantic-clean failed: {clean_res.stdout} {clean_res.stderr}"
print("semantic proof (clean complete baseline): exit 0")

inv = base()
inv["new-data/boreal-pantry/invariants"] = {"all_passed": False, "violations": ["bad"]}
check_case("shared-invariant-failure", inv, "invariants failed")

ref = base()
ref["existing-data/boreal-pantry/replay_results/web/order_accept_guest"] = {"refused": "boom"}
check_case("shared-replay-refusal", ref, "unexpected replay refusal")

eff = base()
eff["existing-data/boreal-pantry/effects/replay_clean"] = False
eff["existing-data/boreal-pantry/effects/unexpected_new_effects"] = True
check_case("restored-external-effects", eff, "unexpected_new_effects")

missing = base()
del missing["existing-data/boreal-pantry/replay_results/web/over_capture_settled"]
check_case("missing-required-step", missing, "missing required replay result")

null_res = base()
null_res["new-data/boreal-pantry/replay_results/web/over_capture_settled"] = None
check_case("null-required-step", null_res, "expected boolean true or non-empty replay result object")

auth_err = base()
auth_err["new-data/boreal-pantry/replay_results/web/payments_poll_pending"] = dict(
    PAY_POLL, auth_errors=1
)
check_case("payment-poll-auth-error", auth_err, "auth_errors")

wrong_denial = base()
wrong_denial["new-data/boreal-pantry/replay_results/pos/auth_revoked_operator_denied"] = {
    "expected_rejection": "denied:Session"
}
check_case("wrong-denial-reason", wrong_denial, "denied:Permission")

pay_activity = base()
pay_activity["new-data/boreal-pantry/replay_results/web/payments_poll_pending"] = dict(
    PAY_POLL, candidates=1, approved=1
)
check_case("payment-poll-activity", pay_activity, "candidates")

for step, field in [
    ("web/mail_process_outbox", "dead_lettered"),
    ("web/mail_process_outbox", "lease_lost"),
    ("bo/mail_process_outbox", "retried"),
    ("bo/mail_process_outbox", "dead_lettered"),
]:
    mail_fail = base()
    mail_fail[f"new-data/boreal-pantry/replay_results/{step}"] = dict(
        MAIL_ZERO, **{field: 1}
    )
    check_case(f"mail-{step.replace('/', '-')}-{field}", mail_fail, field)

for idx, bad_outcome in enumerate([
    "Enqueued { replayed: false }",
    "Enqueued { replayed:false }",
    "Enqueued { replayed:  false }",
]):
    mkt_contradict = base()
    mkt_contradict["new-data/boreal-pantry/replay_results/web/marketing_abandoned_cart"] = {
        "replayed": True,
        "outcome_kind": "enqueued_replay",
        "outcome_replayed": True,
        "outcome": bad_outcome,
    }
    check_case(f"marketing-debug-outcome-{idx}", mkt_contradict, "unexpected extra field")

extra_sentinel = "SENTINEL-PROVE-EXTRA-8833"
extra_field = base()
extra_field["new-data/boreal-pantry/replay_results/bo/order_complete"] = {
    "replayed": True,
    extra_sentinel: True,
}
check_case("extra-field-sentinel", extra_field, "unexpected extra field", forbidden=extra_sentinel)

inv_inconsistent = base()
inv_inconsistent["new-data/boreal-pantry/invariants"] = {
    "all_passed": True,
    "violations": ["hidden invariant breach"],
}
check_case("invariant-nonempty-violations", inv_inconsistent, "invariants failed")

missing_audit = base()
del missing_audit["new-data/boreal-pantry/auth_audit/pos/auth_replay_abort_2"]
check_case("missing-auth-audit", missing_audit, "missing required auth_audit entry")

key_sentinel = "SENTINEL-PROVE-STEP-KEY-7722"
unknown_key = base()
unknown_key[f"new-data/boreal-pantry/replay_results/{key_sentinel}"] = {"replayed": True}
check_case("unknown-step-key-sentinel", unknown_key, "unexpected replay_results key", forbidden=key_sentinel)

gc_red = base()
gc_red["existing-data/boreal-pantry/gift_cards/audit_preview_redacted"] = False
check_case("gift-card-unredacted", gc_red, "audit_preview_redacted")

sentinel = "SENTINEL-PROVE-FLAG-9911"
malformed = base()
malformed["new-data/boreal-pantry/replay_results/bo/order_complete"] = {"replayed": sentinel}
check_case("malformed-flag-sentinel", malformed, "expected boolean true", forbidden=sentinel)

seq_mismatch = base()
seq_mismatch["new-data/boreal-pantry/replay_results/bo/sequence_invoice"] = {
    "created": False,
    "replayed": True,
    "formatted": "CN-000000",
}
check_case("sequence-invoice-wrong-prefix", seq_mismatch, "INV-[0-9]{6}")

eff_contradict = base()
eff_contradict["new-data/boreal-pantry/effects/unexpected_new_effects_summary"] = {
    "moneris_http_calls": 1,
    "moneris_unique_charges": 1,
    "moneris_inquiries": 0,
    "moneris_capture_count": 1,
    "moneris_void_count": 0,
    "moneris_refund_count": 0,
    "mail_transport_attempts": 0,
    "mail_unique_deliveries": 0,
    "mail_delivered_key_count": 0,
    "analytics_event_count": 0,
    "moneris_captures_sha256": "0" * 64,
    "moneris_voids_sha256": "0" * 64,
    "moneris_refunds_sha256": "0" * 64,
    "mail_delivered_keys_sha256": "0" * 64,
    "analytics_events_sha256": "0" * 64,
}
check_case("effects-summary-contradicts-clean", eff_contradict, "contradicts clean effects flags")

state_diff = {
    "db": [
        {
            "table": "baskrel_orders.orders",
            "before_count": 1,
            "after_count": 2,
            "before_sha256": "0" * 64,
            "after_sha256": "1" * 64,
            "symmetric_diff_rows": 1,
        }
    ]
}
unpaired_state = base()
unpaired_state["new-data/boreal-pantry/bo/order_complete_state"] = state_diff
check_case("unpaired-state-summary", unpaired_state, "unpaired state summary")

paired_state = base()
paired_state["new-data/boreal-pantry/bo/order_complete_state"] = state_diff
paired_state["new-data/replayed/boreal-pantry/bo/order_complete_state"] = state_diff
check_case("paired-state-summary-on-clean", paired_state, "unexpected state summary")

inv_raw_sentinel = "SENTINEL-PROVE-INV-RAW-4455"
inv_raw = base()
inv_raw["new-data/boreal-pantry/invariants"]["summary"] = {
    **INVARIANT_SUMMARY,
    "captures_by_order": {inv_raw_sentinel: ["txn-1"]},
}
check_case("invariant-summary-raw-map", inv_raw, "unexpected extra field", forbidden=inv_raw_sentinel)

table_sentinel = "SENTINEL-PROVE-TABLE-3366"
bad_table = base()
bad_table["new-data/boreal-pantry/bo/order_complete_state"] = {
    "db": [
        {
            "table": f"baskrel_{table_sentinel}",
            "before_count": 1,
            "after_count": 1,
            "before_sha256": "0" * 64,
            "after_sha256": "0" * 64,
            "symmetric_diff_rows": 0,
        }
    ]
}
check_case("state-diff-bad-table-sentinel", bad_table, "schema-qualified", forbidden=table_sentinel)
PY

echo "All full-year defects were caught."
