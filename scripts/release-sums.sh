#!/bin/sh
# Writes lua/querent/release.lua, which tells `:Querent install` what to download and which SHA-256
# sum it must have.
#
#   scripts/release-sums.sh v0.1.0 ~/Downloads/SHA256SUMS
#
# The file SHA256SUMS is one of those that the release workflow has attached to the draft release.
# Publish the draft first, then commit what this writes, so that no plugin asks for a release that
# nobody can download.
set -eu

[ $# -eq 2 ] || {
    sed -n '2,/^set/s/^# \{0,1\}//p' "$0"
    exit 2
}
tag=$1
sums=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
cd "$(dirname "$0")/.."

fail() {
    echo "$1" >&2
    exit 1
}

echo "$tag" | grep -qE '^v[0-9]+\.[0-9]+\.[0-9]+$' || fail "'$tag' is not a tag such as v0.1.0."
version=${tag#v}
cargo=$(git show "$tag:Cargo.toml") || fail "There is no tag $tag here."
echo "$cargo" | grep -qx "version = \"$version\"" || fail "Cargo.toml of $tag has another version."
requests=$(git show "$tag:lua/querent/client.lua" | sed -n 's/^M\.REQUESTS = \([0-9][0-9]*\)$/\1/p')
[ -n "$requests" ] || fail "lua/querent/client.lua of $tag has no number of requests."

lines=
for target in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-musl \
    x86_64-unknown-linux-musl; do
    sum=$(awk -v name="querent-$target.tar.gz" '$2 == name { print $1 }' "$sums")
    echo "$sum" | grep -qxE '[0-9a-f]{64}' || fail "$2 has no sum for querent-$target.tar.gz."
    lines="$lines    ['$target'] = '$sum',
"
done

file=lua/querent/release.lua
# The backquotes are for Lua.
# shellcheck disable=SC2016
{
    sed -n '/^return {$/q;p' "$file"
    echo "return {"
    echo "  version = '$version',"
    echo '  --- `REQUESTS` in crates/protocol of that release.'
    echo "  requests = $requests,"
    echo '  --- By target, of the file `querent-<target>.tar.gz`.'
    echo "  sums = {"
    printf '%s' "$lines"
    echo "  },"
    echo "}"
} >"$file.new"
mv "$file.new" "$file"
echo "Wrote $file for $tag."
