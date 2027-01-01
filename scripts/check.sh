#!/bin/sh
# Everything that must pass before a commit. The live tests need scripts/test-db.sh up, and those of
# the plugin need Neovim.
set -eu

cd "$(dirname "$0")/.."

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- --deny warnings
cargo test --workspace --locked --quiet -- --include-ignored
# MariaDB is another server with the same driver.
QUERENT_TEST_MYSQL_PORT=33079 cargo test -p querent-mysql --locked --quiet -- --include-ignored
# Uses the program that the tests have just built.
nvim --clean --headless -l tests/plugin/run.lua
echo "All checks passed."
