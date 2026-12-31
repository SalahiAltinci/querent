#!/bin/sh
# Starts and stops the databases for the live tests. All worktrees share them.
#
#   scripts/test-db.sh up              what scripts/check.sh needs: PostgreSQL, MySQL, Oracle,
#                                      Redis, SSH
#   scripts/test-db.sh up redis        by name: postgres, mysql, mariadb, oracle, redis, ssh
#   scripts/test-db.sh down [names]    these, or all of them
#   scripts/test-db.sh status
set -eu

cd "$(dirname "$0")/.."

compose() {
    docker compose --project-name querent --file compose.yaml --profile '*' "$@"
}

usage() {
    sed -n '2,/^set/s/^# \{0,1\}//p' "$0"
    exit 2
}

# What has to be downloaded, roughly.
size() {
    case $1 in
        postgres) echo "170 MB" ;;
        mysql) echo "230 MB" ;;
        mariadb) echo "120 MB" ;;
        redis) echo "60 MB" ;;
        ssh) echo "10 MB" ;;
        oracle) echo "1.2 GB" ;;
        *)
            echo "There is no test database named '$1'." >&2
            exit 2
            ;;
    esac
}

[ $# -gt 0 ] || usage
command=$1
shift

if ! docker info >/dev/null 2>&1; then
    echo "Docker does not answer. Start it with 'colima start'." >&2
    exit 1
fi

case $command in
    up)
        [ $# -gt 0 ] || set -- postgres mysql oracle redis ssh
        for name in "$@"; do
            size=$(size "$name")
            image=$(sed -n "/^  $name:/,/image:/s/.*image: *//p" compose.yaml)
            if ! docker image inspect "$image" >/dev/null 2>&1; then
                echo "The image $image is missing, downloading about $size."
            fi
        done
        # A container that is already there may be in use by another worktree, whose compose.yaml
        # can differ.
        compose up --detach --wait --no-recreate "$@"
        ;;
    down)
        if [ $# -gt 0 ]; then
            compose rm --stop --force --volumes "$@"
        else
            compose down --volumes
        fi
        ;;
    status) compose ps --all ;;
    *) usage ;;
esac
