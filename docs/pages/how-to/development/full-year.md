# Replay a year of commerce before an upgrade

Run the second store check when a change crosses systems. A new pickup policy can affect web commitments, counter sales and end-of-day reports. A focused [baseline check](store-check.md) can isolate the rule. The annual replay checks the combined consequences.

## Establish a control

Use a reviewed Core checkout with Bash, Git, stable Rust, Python 3 and PostgreSQL 15+ server tools on a Unix system. Run as a non-root user. Both revisions must build with the current [full-year harness](https://github.com/baskrel/baskrel/tree/main/tools/store-check/full-year). Older revisions missing required crates cannot run it.

```sh
scripts/check-store-full-year.sh HEAD HEAD
```

The control uses a synthetic Canadian shop, Boreal Pantry Goods. Expect exit 0, matching revision IDs, `ok: true` and empty differences and replay effects. This run also checks whether the same faulty result occurred on both sides.

The runner executes trusted code locally and creates its own PostgreSQL clusters. Leave database addresses and real dumps out of the command. Allow extra time and disk for first builds. Reusable build files stay under `target/store-check-full-year/`.

## Exercise the candidate

Select the two committed revisions you intend to compare. In this example, review the branch against its base.

```sh
old="$(git rev-parse --verify 'origin/main^{commit}')"
new="$(git rev-parse --verify 'HEAD^{commit}')"
report="$(mktemp)"
status=0
scripts/check-store-full-year.sh "$old" "$new" > "$report" || status=$?
printf 'Exit %s, report %s\n' "$status" "$report"
python3 -m json.tool "$report"
```

Check the revision IDs when present. The checkout supplies one shared probe for both builds. Use `--repo DIR` to read the revisions from another trusted clone. Use `--scenario FILE` to substitute a reviewed [annual scenario](../../reference/development/store-cases.md#annual-scenario) for the default. Keep the first run on the bundled fixture so you have a known comparison point.

## Trace the affected workflow

| Observation | Where to investigate |
| --- | --- |
| Web | Checkout, shipping, tax, company terms, gift cards, authorization recovery, backorders and consent-dependent delivery. |
| Back office | Deferred payments, invoice numbering, outbox dispatch and monthly reports. Check leap day and both Toronto daylight-saving transitions. |
| Point of sale | Multiple shifts, split tenders, register close, counter shortfalls, returns and independent daily totals. |
| Existing data only | The old probe created a database dump. The new probe restored a copy and ran migrations before repeating the commands. Inspect reads of old records and new external effects. |

The verifier checks stock commitments, monetary totals and captures, claim-link redaction, sequence allocation, register-close evidence, gift-card and coupon limits, and the external effects recorded across retries.

## Act on the result

**Exit 1** can include `semantic_violations` even when both `differences` and `replay_effects` are empty. Investigate those violations first. A shared error can produce two identical reports. For a replay difference, inspect the first operation that changed a balance, sent an extra message or repeated a charge. Keep the synthetic case and fix the underlying workflow before upgrading.

**Exit 2** means the run could not establish a comparison. Check tool availability, commit compatibility, dependency pins and the scenario structure. The annual runner rejects `--expected`. Every difference must be resolved here.

The comparator receives sanitized observations. Digest values distinguish changes without printing private-looking values. The run compares business outcomes across independent clusters. Database-generated wall-clock timestamps and random token digests can differ between clusters.

## Verify a harness change

```sh
cargo +stable test --locked -p baskrel-store-full-year
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-store-full-year
```

For a deliberate fault test, run `tools/store-check/full-year/prove.sh HEAD` on a trusted candidate. It uses throwaway clones to check detection of tax truncation, duplicate stock movement, missing consent checks and a counter sale consuming a web hold. Budget several minutes. This proof is separate from normal CI.

A passing synthetic run leaves the store-specific migration rehearsal, approval and [rollback review](../upgrade.md) in place.
