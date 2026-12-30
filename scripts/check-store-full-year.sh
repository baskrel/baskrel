#!/usr/bin/env bash
# Compare two trusted Core revisions across the full-year synthetic Boreal Pantry Goods replay.
# See tools/store-check/README.md.
set -euo pipefail

usage="usage: scripts/check-store-full-year.sh [--repo DIR] [--scenario FILE] OLD_REVISION NEW_REVISION"

# Drop caller functions and environment unconditionally before running any subprocess.
while read -r _ _ name; do unset -f "$name"; done < <(declare -F)
while read -r name; do
    case $name in
        PATH | HOME | CARGO_HOME | RUSTUP_HOME | RUSTUP_TOOLCHAIN) ;;
        *) unset "$name" 2>/dev/null || true ;;
    esac
done < <(compgen -e)
export LC_ALL=C TMPDIR=/tmp RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable}"

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
work="" reported=""
cleanup() {
    status=$?
    [[ -z $work ]] || rm -rf -- "$work"
    if [[ -z $reported && $status != 0 ]]; then
        echo '{"schema":1,"ok":false,"error":"could not check, see stderr"}'
        exit 2
    fi
}
trap cleanup EXIT
fail() {
    echo "Could not check: $*" >&2
    exit 2
}

repo=$root
scenario="$root/tools/store-check/full-year/scenarios/boreal-pantry-2024.json"
revisions=()
while [[ $# != 0 ]]; do
    case $1 in
        --expected)
            fail "Track 2 does not support --expected; Track 2 requires zero differences because Track 1 comparator is immutable."
            ;;
        --repo | --scenario)
            [[ $# -ge 2 ]] || fail "$usage"
            case $1 in
                --repo)
                    [[ -d $2 ]] || fail "no repository directory $2"
                    repo=$(cd "$2" && pwd -P)
                    ;;
                --scenario)
                    [[ -f $2 ]] || fail "no scenario file $2"
                    scenario=$(cd "$(dirname "$2")" && pwd -P)/$(basename "$2")
                    ;;
            esac
            shift 2
            ;;
        -*) fail "$usage" ;;
        *)
            revisions+=("$1")
            shift
            ;;
    esac
done
[[ ${#revisions[@]} == 2 ]] || fail "$usage"
[[ -f $scenario ]] || fail "no scenario file $scenario"

if ! command -v initdb >/dev/null; then
    if [[ -x /opt/homebrew/opt/postgresql@18/bin/initdb ]]; then
        PATH="/opt/homebrew/opt/postgresql@18/bin:$PATH"
    else
        PATH="$(pg_config --bindir):$PATH" || fail "PostgreSQL server tools are not on PATH"
    fi
fi

cache_root="$root/target/store-check-full-year"
mkdir -p "$cache_root"
work=$(mktemp -d "$cache_root/run.XXXXXXXX")

pins() {
    awk '$1 == "name" { name = $3 } $1 == "version" && name != "" { print name, $3; name = "" }' "$1" | sort
}

shas=() versions=() probes=()
for revision in "${revisions[@]}"; do
    sha=$(git -C "$repo" rev-parse --verify --end-of-options "$revision^{commit}") ||
        fail "unknown revision $revision"
    shas+=("$sha")
done

for side in 0 1; do
    sha=${shas[$side]}
    tree=$work/$side
    # Depth 3 mirrors tools/store-check/full-year so ../../../crates/... resolves unmodified.
    probe_dir="$tree/probe/store-check/full-year"
    mkdir -p "$probe_dir"
    git -C "$repo" archive "$sha" Cargo.toml Cargo.lock crates docs | tar -x -C "$tree"
    find "$tree" -type f -exec touch {} +
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$tree/Cargo.toml")
    [[ -n $version ]] || fail "no workspace version in $sha"

    cp "$root/tools/store-check/build.rs" "$probe_dir/../"
    cp -R "$root/tools/store-check/full-year/Cargo.toml" \
        "$root/tools/store-check/full-year/src" \
        "$root/tools/store-check/full-year/scenarios" \
        "$probe_dir/"
    printf '\n[workspace]\n' >>"$probe_dir/Cargo.toml"
    cp "$tree/Cargo.lock" "$probe_dir/Cargo.lock"

    echo "Building the full-year probe against $version ($sha)" >&2
    target="$cache_root/$sha"
    cargo build --quiet --manifest-path "$probe_dir/Cargo.toml" \
        --target-dir "$target" --bin baskrel-store-full-year-probe >&2
    drift=$(comm -13 <(pins "$tree/Cargo.lock") <(pins "$probe_dir/Cargo.lock") |
        sed '/^"baskrel-store-full-year" /d')
    [[ -z $drift ]] || fail "the full-year probe needs packages missing from the lockfile of $sha: $drift"
    cp "$target/debug/baskrel-store-full-year-probe" "$work/probe-$side"
    versions+=("$version") probes+=("$work/probe-$side")
done

cargo build --quiet --locked --manifest-path "$root/Cargo.toml" \
    --target-dir "$cache_root/compare" -p baskrel-store-check --bin baskrel-store-compare >&2

probe() { # side mode
    /usr/bin/env -i PATH="$PATH" HOME="$work" LC_ALL=C \
        "${probes[$1]}" "$2" "$work/store.dump" "$scenario" >"$work/$2.json" ||
        fail "the full-year probe for ${versions[$1]} failed"
}
probe 0 old
probe 1 new

# Verify semantic integrity and confidentiality AND project sanitized comparison
# copies BEFORE invoking the immutable Track 1 comparator so asymmetric malformed
# fields, dynamic values, or unknown keys never leak through raw comparator diffs.
semantic_status=0
/usr/bin/env -i PATH="$PATH" HOME="$work" LC_ALL=C \
    "${probes[1]}" verify-report "$work/old.json" "$work/new.json" \
    --write-sanitized "$work/old.sanitized.json" "$work/new.sanitized.json" \
    >"$work/semantic.json" || semantic_status=$?
if [[ $semantic_status != 0 && $semantic_status != 1 ]]; then
    fail "the full-year semantic report verifier failed"
fi
if [[ $semantic_status == 1 ]]; then
    reported=1
    python3 -I - "$work/semantic.json" <<'PY'
import json, sys
semantic = json.load(open(sys.argv[1]))
print(json.dumps({
    "schema": 1,
    "ok": False,
    "differences": [],
    "replay_effects": [],
    "semantic_violations": semantic.get("violations", []),
}))
PY
    exit 1
fi

compare_status=0
"$cache_root/compare/debug/baskrel-store-compare" \
    --old "$work/old.sanitized.json" \
    --new "$work/new.sanitized.json" \
    --old-revision "${shas[0]}" --old-version "${versions[0]}" \
    --new-revision "${shas[1]}" --new-version "${versions[1]}" \
    --new-tree "$work/1" >"$work/compare.json" || compare_status=$?

reported=1
cat "$work/compare.json"
exit "$compare_status"
