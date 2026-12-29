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

# Nothing inherited may point a helper or a test at another database.
while read -r name; do unset "$name"; done < <(compgen -e PG)
unset DATABASE_URL BASKREL_TEST_DATABASE_URL

# Private socket and fresh data directory. Never connect to an existing server.
cluster=$(mktemp -d /tmp/baskrel-pg.XXXXXXXX)
isolated() {
    /usr/bin/env -i PATH="$PATH" HOME="$cluster" LC_ALL=C "$@"
}
cleanup() {
    if [[ -f "$cluster/data/postmaster.pid" ]]; then
        isolated pg_ctl -D "$cluster/data" -m fast -w stop || return 1
    fi
    rm -rf -- "$cluster"
}
trap cleanup EXIT
isolated initdb -D "$cluster/data" -U postgres --no-locale -E UTF8 --auth-local=trust --auth-host=reject >/dev/null
isolated pg_ctl -D "$cluster/data" -l "$cluster/server.log" -o "-k $cluster -h '' -p 5432 -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c max_connections=200" -w start
export BASKREL_TEST_DATABASE_URL="postgresql://postgres@localhost:5432/postgres?host=$cluster"
if [[ $# == 0 ]]; then set -- --workspace; fi
cargo test --locked "$@" -- --ignored
