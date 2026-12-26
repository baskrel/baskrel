#!/usr/bin/env bash
# Compare what two trusted Core revisions do for the same made-up stores.
# See tools/store-check/README.md.
set -euo pipefail

usage="usage: scripts/check-store.sh [--repo DIR] [--cases DIR]... [--expected FILE] OLD_REVISION NEW_REVISION"

# Before anything else, drop the caller's environment, so that no database URL,
# PG* setting, Git redirection or build override reaches a subprocess. This is
# unconditional: no argument or variable skips it.
while read -r _ _ name; do unset -f "$name"; done < <(declare -F)
while read -r name; do
    case $name in
        PATH | HOME | CARGO_HOME | RUSTUP_HOME | RUSTUP_TOOLCHAIN) ;;
        *) unset "$name" 2>/dev/null || true ;;
    esac
done < <(compgen -e)
export LC_ALL=C TMPDIR=/tmp RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable}"

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
cluster="" work="" reported=""
cleanup() {
    status=$?
    if [[ -n $cluster && -f $cluster/data/postmaster.pid ]]; then
        isolated pg_ctl -D "$cluster/data" -m fast -w stop >&2 || echo "Stop PostgreSQL in $cluster by hand." >&2
    fi
    [[ -z $cluster ]] || rm -rf -- "$cluster"
    [[ -z $work ]] || rm -rf -- "$work"
    if [[ -z $reported && $status != 0 ]]; then
        echo '{"schema":1,"ok":false,"error":"could not check, see stderr"}'
        exit 2
    fi
}
trap cleanup EXIT
# PostgreSQL and the probes get an empty environment and an empty home, without
# password, service or startup files.
isolated() {
    /usr/bin/env -i PATH="$PATH" HOME="$cluster" LC_ALL=C "$@"
}
fail() {
    echo "Could not check: $*" >&2
    exit 2
}

repo=$root expected="" case_dirs=("$root/tools/store-check/cases") revisions=()
while [[ $# != 0 ]]; do
    case $1 in
        --repo | --cases | --expected)
            [[ $# -ge 2 ]] || fail "$usage"
            case $1 in
                --repo) repo=$2 ;;
                --cases) case_dirs+=("$(cd "$2" && pwd -P)") || fail "no case directory $2" ;;
                --expected)
                    [[ -f $2 ]] || fail "no expectations file $2"
                    expected=$(cd "$(dirname "$2")" && pwd -P)/$(basename "$2")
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

case_files=()
for directory in "${case_dirs[@]}"; do
    found=0
    for file in "$directory"/*.json; do
        [[ -f $file ]] || continue
        case_files+=("$file")
        found=1
    done
    [[ $found == 1 ]] || fail "no *.json cases in $directory"
done

if ! command -v initdb >/dev/null; then
    PATH="$(pg_config --bindir):$PATH" || fail "PostgreSQL server tools are not on PATH"
fi

mkdir -p "$root/target/store-check"
work=$(mktemp -d "$root/target/store-check/run.XXXXXXXX")

pins() {
    awk '$1 == "name" { name = $3 } $1 == "version" && name != "" { print name, $3; name = "" }' "$1" | sort
}

shas=() versions=() probes=()
for revision in "${revisions[@]}"; do
    sha=$(git -C "$repo" rev-parse --verify --end-of-options "$revision^{commit}") ||
        fail "unknown revision $revision"
    shas+=("$sha")
done

# Accepting a change relies on the new revision's upgrade notes, so they must
# first pass the release rules of this checkout, as they would in CI.
if [[ -n $expected ]]; then
    git -C "$repo" merge-base --is-ancestor "${shas[0]}" "${shas[1]}" ||
        fail "--expected needs OLD_REVISION to be an ancestor of NEW_REVISION"
    git clone --quiet --shared --no-checkout "$repo" "$work/rules" >&2
    git -C "$work/rules" checkout --quiet --detach "${shas[1]}" >&2
    (cd "$work/rules" && python3 -I -B "$root/scripts/check-release.py" --base "${shas[0]}") >&2 ||
        fail "the upgrade notes of ${shas[1]} break the release rules"
fi

for side in 0 1; do
    sha=${shas[$side]}
    tree=$work/$side
    mkdir -p "$tree/probe/store-check"
    git -C "$repo" archive "$sha" Cargo.toml Cargo.lock crates docs | tar -x -C "$tree"
    # Archives carry the commit time, which Cargo could take for an older, cached
    # build. Make it rebuild the path crates; dependencies stay cached.
    find "$tree" -type f -exec touch {} +
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$tree/Cargo.toml")
    [[ -n $version ]] || fail "no workspace version in $sha"
    # The same store code, from this checkout, inside each revision's tree.
    cp -R "$root/tools/store-check/Cargo.toml" "$root/tools/store-check/build.rs" \
        "$root/tools/store-check/src" "$tree/probe/store-check/"
    printf '\n[workspace]\n' >>"$tree/probe/store-check/Cargo.toml"
    cp "$tree/Cargo.lock" "$tree/probe/store-check/Cargo.lock"
    echo "Building the probe against $version ($sha)" >&2
    target=$root/target/store-check/$sha
    cargo build --quiet --manifest-path "$tree/probe/store-check/Cargo.toml" \
        --target-dir "$target" --bin baskrel-store-probe >&2
    drift=$(comm -13 <(pins "$tree/Cargo.lock") <(pins "$tree/probe/store-check/Cargo.lock") |
        sed '/^"baskrel-store-check" /d')
    [[ -z $drift ]] || fail "the probe needs packages missing from the lockfile of $sha: $drift"
    cp "$target/debug/baskrel-store-probe" "$work/probe-$side"
    versions+=("$version") probes+=("$work/probe-$side")
done

cargo build --quiet --locked --manifest-path "$root/Cargo.toml" \
    --target-dir "$root/target/store-check/compare" -p baskrel-store-check --bin baskrel-store-compare >&2

# Private socket and fresh data directory. Never connect to an existing server.
cluster=$(mktemp -d /tmp/baskrel-check.XXXXXXXX)
isolated initdb -D "$cluster/data" -U postgres --no-locale -E UTF8 --auth-local=trust --auth-host=reject >/dev/null
isolated pg_ctl -D "$cluster/data" -l "$cluster/server.log" -o "-k $cluster -h '' -p 5432" -w start >&2
for database in upgrade fresh; do
    isolated "${probes[0]}" init "$cluster" "$database" >/dev/null || fail "cannot create $database"
done

probe() { # side mode database output
    isolated "${probes[$1]}" "$2" "$cluster" "$3" "${case_files[@]}" >"$work/$4.json" ||
        fail "the probe for ${versions[$1]} failed ($2 on $3)"
}
probe 0 seed upgrade old-new
probe 0 read upgrade old-existing
probe 1 read upgrade new-existing # migrates the old store's data in place
probe 1 seed fresh new-new

arguments=(
    --old "$work/old-new.json,$work/old-existing.json"
    --new "$work/new-new.json,$work/new-existing.json"
    --old-revision "${shas[0]}" --old-version "${versions[0]}"
    --new-revision "${shas[1]}" --new-version "${versions[1]}"
    --new-tree "$work/1"
)
[[ -z $expected ]] || arguments+=(--expected "$expected")
reported=1
"$root/target/store-check/compare/debug/baskrel-store-compare" "${arguments[@]}"
