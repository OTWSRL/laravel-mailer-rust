#!/bin/sh
# Everything, in one command: ./test-all.sh
# It stops at the first failure and exits with that step's status.
#
# ./test-all.sh --quick runs the part that needs no Docker and no browser, in a few minutes: the
# lock file, format, lint, the Rust tests on SQLite, two copies of the example site racing on
# SQLite, and what the crate would publish. It is the check before a push; the whole script is the
# check before a release.
#
# The whole script then runs the Rust tests and the races on PostgreSQL, MySQL and MariaDB, and the
# browser tests in Chromium, Firefox and WebKit.
#
# What it uses, and what it starts and removes:
# - The three servers of tests/databases.yml, the Compose project `mailer-tests`: PostgreSQL on 54991,
#   MySQL on 33991 and MariaDB on 33992, on this machine's own address. They have to be running: this
#   script says how to start them, and never starts, stops or removes one. On them it makes and drops
#   only its own databases: mailer_tests, mailer_e2e, one more for each test that needs several connections
#   at once (their names are in `apart` below), and the copies of the first that the framework makes for
#   tests running at once.
# - The example site on 127.0.0.1:8991 and 8992, which tests/races.sh and the browser tests start
#   and stop.
# - One run at a time: a second one would drop the first one's databases under it.
set -eu
# A shell that sets this would send `cd` to another folder of the same name.
unset CDPATH
# Nothing a shell exported under these names plays a part.
unset E2E_DATABASE E2E_DATABASE_URL MAILER_TEST_DATABASE_URL
cd "$(dirname "$0")"
quick=
case "${1:-}" in
    '') ;;
    --quick) quick=1 ;;
    *)
        echo "usage: ./test-all.sh [--quick]" >&2
        exit 2
        ;;
esac

step() { printf '\n== %s\n' "$1"; }

step "The start script takes a server's name and no address"
for asked in 'postgres://postgres@127.0.0.1:54991/mailer_e2e' 'sqlite ' 'POSTGRES' '/mailer_e2e'; do
    if said=$(E2E_DATABASE="$asked" ./e2e/serve.sh prepare 2>&1); then
        echo "e2e/serve.sh ran with E2E_DATABASE=$asked" >&2
        exit 1
    fi
    case "$said" in
        "E2E_DATABASE is one of sqlite, postgres, mysql or mariadb"*) ;;
        *)
            echo "e2e/serve.sh was not stopped by its own rule for E2E_DATABASE=$asked: $said" >&2
            exit 1
            ;;
    esac
done

step "The lock file holds one version of the framework"
# Spatie's crates take any Laravel Rust from 0.3 up, and the admin takes 0.7. A lock file can hold
# another one beside 0.7, and nothing compiles then.
versions=$(awk '/^name = "laravel-rust"$/ { getline; print }' Cargo.lock)
if [ "$versions" != 'version = "0.7.0"' ]; then
    echo "Cargo.lock holds these versions of laravel-rust: $versions" >&2
    echo "It has to hold 0.7.0 and no other: cargo update -p laravel-rust@<the other> --precise 0.7.0" >&2
    exit 1
fi

step "Rust: format, lint"
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
# Without SMTP the rest of the package stands by itself.
cargo clippy --lib --no-default-features --features laravel/database-sqlite --locked -- -D warnings

step "Rust tests on SQLite"
cargo test --workspace --locked

mkdir -p target
step "Two copies at the same moment, on SQLite"
./tests/races.sh sqlite

step "What the crate would publish"
# `--offline`: the list needs nothing from a registry, and asking one would tell it this crate's
# name before it is published.
packed=$(cargo package --list --allow-dirty --offline)
# Only what git keeps is published. Cargo writes the first three itself.
while IFS= read -r file; do
    case "$file" in .cargo_vcs_info.json | Cargo.toml.orig | Cargo.lock) continue ;; esac
    if ! git ls-files --error-unmatch -- "$file" >/dev/null 2>&1; then
        echo "The crate would publish $file, which git doesn't keep." >&2
        exit 1
    fi
done <<LIST
$packed
LIST
# Everything the build reads goes out: the sources, and the migration the crate carries.
git ls-files -- src database/migrations build.rs | while IFS= read -r file; do
    if ! printf '%s\n' "$packed" | grep -qxF -- "$file"; then
        echo "The crate would be published without $file." >&2
        exit 1
    fi
done
# Cargo packs and builds the crate alone only once the admin it names is on a registry at the
# version it names. Until then the two checks above stand for it.

if [ -n "$quick" ]; then
    printf '\nQuick: the three database servers and the browser tests were not run.\n'
    exit 0
fi

step "The servers: PostgreSQL, MySQL and MariaDB"
if ! docker info >/dev/null 2>&1; then
    echo "Docker isn't running, and the rest needs it. Start Docker and run this again." >&2
    exit 1
fi
for server in "postgres 5432 54991" "mysql 3306 33991" "mariadb 3306 33992"; do
    set -- $server
    state=$(docker inspect --format '{{.State.Status}} {{if .State.Health}}{{.State.Health.Status}}{{end}}' "mailer-tests-$1-1" 2>/dev/null || true)
    if [ "$state" != "running healthy" ]; then
        echo "The test database mailer-tests-$1-1 isn't running and healthy (it is: ${state:-not there})." >&2
        echo "Start the three with:  docker compose -p mailer-tests -f tests/databases.yml up -d --wait" >&2
        echo "and remove them when you are done with:  docker compose -p mailer-tests -f tests/databases.yml down --volumes" >&2
        exit 1
    fi
    # The tests reach the servers by their ports, and this script by their containers' names.
    listens=$(docker port "mailer-tests-$1-1" "$2" 2>/dev/null || true)
    if [ "$listens" != "127.0.0.1:$3" ]; then
        echo "mailer-tests-$1-1 listens on '$listens' and not on 127.0.0.1:$3: it wasn't made from tests/databases.yml." >&2
        exit 1
    fi
done
postgres() { docker exec mailer-tests-postgres-1 psql -U postgres "$@"; }
mysql() { docker exec mailer-tests-mysql-1 mysql -uroot "$@"; }
mariadb() { docker exec mailer-tests-mariadb-1 mariadb -uroot "$@"; }
# The copies of the tests' database that the framework makes, by the names it gives them.
drop_copies() {
    for copy in $(postgres -Atc "SELECT datname FROM pg_database WHERE datname LIKE 'mailer\_tests\_unit\_%'" 2>/dev/null); do
        postgres -qc "DROP DATABASE IF EXISTS \"$copy\" WITH (FORCE)" >/dev/null 2>&1 || true
    done
    for server in mysql mariadb; do
        for copy in $($server -N -B -e "SHOW DATABASES LIKE 'mailer\_tests\_unit\_%'" 2>/dev/null); do
            $server -e "DROP DATABASE IF EXISTS \`$copy\`" >/dev/null 2>&1 || true
        done
    done
}
trap drop_copies EXIT
trap 'exit 130' INT TERM
drop_copies
# The tests' `apart` (tests/common/mod.rs) names them.
apart="mailer_second_look mailer_waiting_entries mailer_locked_inside mailer_behind mailer_behind_copy mailer_beside mailer_held mailer_locked mailer_locked_log mailer_readers mailer_snapshot mailer_tabs mailer_late mailer_crossed mailer_transaction mailer_version mailer_word mailer_one_word mailer_no_roles mailer_patient mailer_ended"
for database in mailer_tests mailer_e2e $apart; do
    postgres -qc "DROP DATABASE IF EXISTS $database WITH (FORCE)" -c "CREATE DATABASE $database"
    mysql -e "DROP DATABASE IF EXISTS $database; CREATE DATABASE $database"
    mariadb -e "DROP DATABASE IF EXISTS $database; CREATE DATABASE $database"
done

while IFS='|' read -r name url <&3; do
    step "Rust tests on $name"
    MAILER_TEST_DATABASE_URL="$url/mailer_tests" cargo test --locked
    step "Two copies at the same moment, on $name"
    ./tests/races.sh "$name"
done 3<<LIST
postgres|postgres://postgres@127.0.0.1:54991
mysql|mysql://root@127.0.0.1:33991
mariadb|mariadb://root@127.0.0.1:33992
LIST

step "Browser tests in Chromium, Firefox and WebKit"
npm ci --no-audit --no-fund
npx tsc --noEmit
E2E_ENGINES=all npx playwright test

printf '\nAll checks passed.\n'
