#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if ! command -v initdb >/dev/null; then
    if [[ -x /opt/homebrew/opt/postgresql@18/bin/initdb ]]; then
        export PATH="/opt/homebrew/opt/postgresql@18/bin:$PATH"
    else
        export PATH="$(pg_config --bindir):$PATH"
    fi
fi

# Private socket and fresh data directory. Never connect to an existing server.
cluster=$(mktemp -d /tmp/baskrel-pg.XXXXXXXX)
cleanup() {
    if [[ -f "$cluster/data/postmaster.pid" ]]; then
        pg_ctl -D "$cluster/data" -m fast -w stop || return 1
    fi
    rm -rf -- "$cluster"
}
trap cleanup EXIT
initdb -D "$cluster/data" -U postgres --no-locale -E UTF8 --auth-local=trust --auth-host=reject >/dev/null
pg_ctl -D "$cluster/data" -l "$cluster/server.log" -o "-k $cluster -h '' -p 5432" -w start
export BASKREL_TEST_DATABASE_URL="postgresql://postgres@localhost:5432/postgres?host=$cluster"
if [[ $# == 0 ]]; then set -- --workspace; fi
cargo test --locked "$@" -- --ignored
