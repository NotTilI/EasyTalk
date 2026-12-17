#!/usr/bin/env sh
# Baut EasyTalk im Release-Modus (Linux) und legt das Binary in ./dist ab.
# Benötigt: Rust, pkg-config, libasound2-dev (ALSA)
set -e
cd "$(dirname "$0")"
cargo build --release
rm -rf dist
mkdir -p dist
cp target/release/easytalk dist/EasyTalk
echo "Fertig: dist/EasyTalk"
