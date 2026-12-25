#!/bin/sh
# The email log at a million mails, on one database after the other, with what each page and each
# clean-up takes:
#
#   ./tests/size.sh [sqlite] [postgres] [mysql] [mariadb]
#
# Without a name it runs on all four. The three servers are those of tests/databases.yml, running
# and healthy. It takes some minutes and about 1 GB for each database, so ./test-all.sh leaves it
# out: run it when the log's statements change.
set -eu
unset CDPATH
cd "$(dirname "$0")/.."
[ "$#" -gt 0 ] || set -- sqlite postgres mysql mariadb
mkdir -p target
for name in "$@"; do
    case "$name" in
        sqlite)
            rm -f target/size.sqlite*
            url="sqlite://$PWD/target/size.sqlite?mode=rwc"
            ;;
        postgres)
            url="postgres://postgres@127.0.0.1:54991/mailer_tests"
            docker exec mailer-tests-postgres-1 psql -U postgres -qc "DROP DATABASE IF EXISTS mailer_tests WITH (FORCE)" -c "CREATE DATABASE mailer_tests"
            ;;
        mysql)
            url="mysql://root@127.0.0.1:33991/mailer_tests"
            docker exec mailer-tests-mysql-1 mysql -uroot -e "DROP DATABASE IF EXISTS mailer_tests; CREATE DATABASE mailer_tests"
            ;;
        mariadb)
            url="mariadb://root@127.0.0.1:33992/mailer_tests"
            docker exec mailer-tests-mariadb-1 mariadb -uroot -e "DROP DATABASE IF EXISTS mailer_tests; CREATE DATABASE mailer_tests"
            ;;
        *)
            echo "usage: ./tests/size.sh [sqlite] [postgres] [mysql] [mariadb]" >&2
            exit 2
            ;;
    esac
    printf '\n== A million mails on %s\n' "$name"
    MAILER_TEST_DATABASE_URL="$url" cargo test --locked --test size -- --ignored --nocapture
    rm -f target/size.sqlite*
done
