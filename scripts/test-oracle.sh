#!/bin/sh
# All tests of the Oracle driver, also those that `scripts/check.sh` leaves out: urgent bytes, a
# server that answers nonsense, 5,000 tables, and the definition of every kind of object. Only for
# the virtual machine:
#
#   scripts/vm.sh run 'scripts/test-oracle.sh'
#
# That takes half an hour when the machine is busy. Where a command may not run that long, one part
# at a time: `usual` (all tests in their usual size), `random` (nonsense), `large` (catalogs of
# thousands of objects).
#
# It starts a server of its own, because the usual one for tests doesn't listen for urgent bytes.
# Without port forwarding in between, which would swallow them.
set -eu

cd "$(dirname "$0")/.."

if [ "$(uname)" != Linux ]; then
    echo "This only runs in the virtual machine: scripts/vm.sh run 'scripts/test-oracle.sh'" >&2
    exit 1
fi

part=${1:-all}
case $part in
    all | usual | random | large) ;;
    *) echo "There is no part '$part'. The parts are usual, random and large." >&2; exit 2 ;;
esac

name=querent-oracle-urgent
image=$(sed -n '/^  oracle:/,/image:/s/.*image: *//p' compose.yaml)
settings=/opt/oracle/oradata/dbconfig/FREE/sqlnet.ora

# Another run would remove this server in the middle of a test, and two don't fit into the memory.
exec 9>"/tmp/$name.lock"
if ! flock --nonblock 9; then
    echo "Another run of these tests is going on. Waiting for its end." >&2
    flock 9
fi

stop() { docker rm --force "$name" >/dev/null 2>&1 || true; }
stop
trap stop EXIT INT TERM
docker run --detach --name "$name" --network host \
    --env ORACLE_PASSWORD=querent --env ORACLE_DATABASE=querent \
    --env APP_USER=querent --env APP_USER_PASSWORD=querent "$image" >/dev/null
tries=0
until docker exec "$name" healthcheck.sh querent >/dev/null 2>&1; do
    tries=$((tries + 1))
    [ "$tries" -lt 100 ] || { docker logs --tail 20 "$name" >&2; exit 1; }
    sleep 3
done
docker exec "$name" sed -i 's/DISABLE_OOB=ON/DISABLE_OOB=OFF/' "$settings"

export QUERENT_TEST_ORACLE_PORT=1521 QUERENT_TEST_URGENT=1
if [ "$part" = all ] || [ "$part" = usual ]; then
    cargo test --locked --quiet -p querent-oracle -- --include-ignored
    # By itself, because it changes what every login on the server may do.
    QUERENT_TEST_ALONE=1 cargo test --locked --quiet -p querent-oracle --test read_only -- \
        --include-ignored a_right_that_everybody_has
fi
if [ "$part" = all ] || [ "$part" = random ]; then
    QUERENT_STRESS=300 cargo test --locked --quiet -p querent-oracle --test anything -- --nocapture
fi
if [ "$part" = all ] || [ "$part" = large ]; then
    QUERENT_STRESS=1 cargo test --locked --quiet -p querent-oracle --test describing -- \
        --include-ignored --nocapture
fi
if [ "$part" = all ]; then
    echo "All tests of the Oracle driver passed."
else
    echo "The part '$part' of the tests of the Oracle driver passed."
fi
