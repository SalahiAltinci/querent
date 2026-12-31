#!/usr/bin/env bash
# Runs dangerous tests in a virtual machine that can't see the files of this computer: fuzzing,
# input that uses up memory, killing at random, hostile servers, attacks. Needs Colima.
#
#   scripts/vm.sh up              creates or starts the machine, with Rust and Docker in it
#   scripts/vm.sh run 'command'   copies this worktree into the machine and runs the command there
#   scripts/vm.sh down            stops the machine
#
# Each worktree has its own folder there, ~/work/<name of the worktree>. A command may run for 30
# minutes, or for as long as VM_TIMEOUT says, such as `VM_TIMEOUT=2h`. The test databases inside
# the machine are separate ones: scripts/vm.sh run 'scripts/test-db.sh up'
set -euo pipefail

cd "$(dirname "$0")/.."

profile=querent

usage() {
    sed -n '2,/^set/s/^# \{0,1\}//p' "$0"
    exit 2
}

# Runs a script in the machine, with the other arguments as $1 and so on.
inside() {
    script=$1
    shift
    colima ssh --profile "$profile" -- sh -c "$script" sh "$@"
}

# Shared folders would let a test reach the files of this computer.
check_isolation() {
    if ! inside '! mount | grep -qE "type (virtiofs|9p|fuse.sshfs) "'; then
        echo "The machine shares folders with this computer, so nothing runs in it." >&2
        echo "Remove it with 'colima delete $profile', then 'scripts/vm.sh up' creates it again." >&2
        exit 1
    fi
}

[ $# -gt 0 ] || usage
command=$1
shift

case $command in
    up)
        # Without --activate=false, every other use of Docker would move into this machine.
        colima start "$profile" --mount none --port-forwarder none --activate=false \
            --ssh-config=false --cpus 6 --memory 12 --disk 40
        check_isolation
        inside '
            set -eu
            if ! command -v gcc expect age sqlite3 >/dev/null; then
                sudo apt-get update -qq
                sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
                    --no-install-recommends gcc libc6-dev expect age sqlite3 >/dev/null
            fi
            if ! [ -x ~/.cargo/bin/rustup ]; then
                curl -sSf --proto =https https://sh.rustup.rs -o /tmp/rustup.sh
                sh /tmp/rustup.sh -y -q --profile minimal --default-toolchain "$1" \
                    -c rustfmt -c clippy
            fi
            # The disk is small, and each worktree builds its own `target`.
            printf "[build]\nincremental = false\n[profile.dev]\ndebug = \"line-tables-only\"\n" \
                >~/.cargo/config.toml
        ' "$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)"
        ;;
    run)
        [ $# -eq 1 ] || usage
        name=$(basename "$PWD")
        check_isolation
        # The build output in `target` stays from one run to the next.
        git ls-files --cached --others --exclude-standard -z |
            while IFS= read -r -d '' file; do
                [ ! -e "$file" ] || printf '%s\0' "$file"
            done |
            COPYFILE_DISABLE=1 tar --create --null --files-from - --file - |
            inside '
                set -eu
                mkdir -p ~/work/"$1"
                cd ~/work/"$1"
                find . -mindepth 1 -maxdepth 1 ! -name target -exec rm -r {} +
                tar --extract --file - --warning=no-unknown-keyword
            ' "$name"
        inside '
            cd ~/work/"$1"
            . ~/.cargo/env
            exec timeout --kill-after=10 "$3" sh -c "$2"
        ' "$name" "$1" "${VM_TIMEOUT:-30m}" </dev/null
        ;;
    down) colima stop "$profile" ;;
    *) usage ;;
esac
