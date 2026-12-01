#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
target=x86_64-unknown-linux-musl
cargo zigbuild --release --locked --target "$target" "$@"

mkdir -p dist
install -m 0755 "target/$target/release/garmin-mcp" dist/garmin-mcp
python3 scripts/verify_release.py dist/garmin-mcp
