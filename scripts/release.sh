#!/bin/sh
# Builds the program as it is handed out, with the licenses of what is inside, into
# dist/querent-<target>.tar.gz, and writes its SHA-256 sum next to it.
#
#   scripts/release.sh              for the computer that this runs on
#   scripts/release.sh <target>     such as x86_64-apple-darwin on a Mac with ARM
#
# On Linux it is always the build with musl, which needs no libraries. That takes
# `apt install musl-tools` and `rustup target add <arch>-unknown-linux-musl`.
# On a Mac it needs nothing but Rust. It publishes nothing.
set -eu

cd "$(dirname "$0")/.."

host=$(rustc -vV | sed -n 's/^host: //p')
target=${1:-$(printf '%s' "$host" | sed 's/-linux-gnu$/-linux-musl/')}
case $target in
    aarch64-apple-darwin | x86_64-apple-darwin) ;;
    aarch64-unknown-linux-musl | x86_64-unknown-linux-musl) ;;
    *)
        echo "There is no finished program for '$target'. See the top of $0." >&2
        exit 2
        ;;
esac

# The program names the files that it was built from, for its own error messages. Without this it
# would name the folders of whoever has built it.
root=$(pwd)
cargo_home=${CARGO_HOME:-$HOME/.cargo}
# Not RUSTFLAGS and plain CFLAGS, which are split at spaces, and a folder can have one.
separator=$(printf '\037')
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$cargo_home=/cargo$separator--remap-path-prefix=$root=/querent"
CC_SHELL_ESCAPED_FLAGS=1
# As one word of a shell, which is how `cc` reads CFLAGS with CC_SHELL_ESCAPED_FLAGS.
word() {
    printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
}
CFLAGS="$(word "-ffile-prefix-map=$cargo_home=/cargo") $(word "-ffile-prefix-map=$root=/querent")"
export CARGO_ENCODED_RUSTFLAGS CC_SHELL_ESCAPED_FLAGS CFLAGS
# The oldest macOS that the program runs on. Without this, the C code would ask for a newer one.
export MACOSX_DEPLOYMENT_TARGET=11.0

CARGO_PROFILE_RELEASE_STRIP=symbols \
    cargo build --release --locked --package querent --target "$target"

stage=target/$target/package
rm -rf "$stage"
mkdir -p "$stage" dist
cp "target/$target/release/querent" LICENSE "$stage/"
python3 -I scripts/release-licenses.py "$target" "$stage/THIRD-PARTY-LICENSES.txt"

# With Python and not with `tar`, which would note the name of whoever has built it and the time,
# and differs between macOS and Linux. So the same files give the same package.
python3 -I - "$stage" "dist/querent-$target.tar.gz" <<'PYTHON'
import gzip, hashlib, os, sys, tarfile

stage, package = sys.argv[1], sys.argv[2]


def nameless(entry):
    entry.uid = entry.gid = entry.mtime = 0
    entry.uname = entry.gname = ""
    entry.mode = 0o755 if entry.name == "querent" else 0o644
    return entry


with open(package, "wb") as file, gzip.GzipFile(filename="", mode="wb", fileobj=file, mtime=0) as packed:
    with tarfile.open(fileobj=packed, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for name in sorted(os.listdir(stage)):
            archive.add(os.path.join(stage, name), arcname=name, filter=nameless)
with open(package, "rb") as file:
    digest = hashlib.sha256(file.read()).hexdigest()
# The format of `sha256sum`, which `sha256sum -c` checks.
with open(package + ".sha256", "w") as file:
    file.write("%s  %s\n" % (digest, os.path.basename(package)))
print("%s  %.1f MB  %s" % (package, os.path.getsize(package) / 1e6, digest))
PYTHON
