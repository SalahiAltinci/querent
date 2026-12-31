#!/bin/sh
# Everything that must pass before a commit. The live tests need
# scripts/test-db.sh up postgres mysql oracle
set -eu

cd "$(dirname "$0")/.."

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- --deny warnings
cargo test --workspace --locked --quiet -- --include-ignored
echo "All checks passed."
