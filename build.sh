#!/usr/bin/env sh
# Builds EasyTalk in release mode (Linux) and puts the binary into ./dist.
# Requires: Rust, pkg-config, libasound2-dev (ALSA)
set -e
cd "$(dirname "$0")"
cargo build --release
rm -rf dist
mkdir -p dist
cp target/release/easytalk dist/EasyTalk
echo "Done: dist/EasyTalk"
