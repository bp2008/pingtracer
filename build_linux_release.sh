#!/usr/bin/env bash
# Builds PingTracer for Linux on the machine it runs on: Releases/linux-<arch>/PingTracer, one file with the user
# interface inside.
#
# Needs Rust (https://rustup.rs), Node.js (https://nodejs.org) and Tauri's build packages.  On Debian and Ubuntu:
#   sudo apt install build-essential pkg-config curl file libssl-dev libxdo-dev libwebkit2gtk-4.1-dev \
#       libayatana-appindicator3-dev librsvg2-dev
# The finished program needs WebKitGTK 4.1 and GTK 3, which most desktop distributions already have.  It runs on
# distributions at least as new as the one it was built on (glibc), so build releases on the oldest one to support:
# Ubuntu 22.04 is the oldest with WebKitGTK 4.1.
set -euo pipefail
cd "$(dirname "$0")"
OUT="Releases/linux-$(uname -m)"
export PATH="$HOME/.cargo/bin:$PATH"
command -v cargo >/dev/null || { echo "Rust is not installed. Get it from https://rustup.rs"; exit 1; }
command -v npm >/dev/null || { echo "Node.js is not installed. Get it from https://nodejs.org"; exit 1; }

echo
echo "=== Building the user interface (ui/dist) ==="
cd ui
# npm ci reinstalls every package, so it runs only when package-lock.json is newer than the last install.
[ node_modules/.package-lock.json -nt package-lock.json ] || npm ci --no-audit --no-fund
# vite.config.js keeps the timestamps of unchanged files, so an unchanged user interface does not make cargo recompile.
node_modules/.bin/vite build
cd ..

echo
echo "=== Building PingTracer ==="
cd src-tauri
# tauri/custom-protocol embeds ui/dist in the executable (without it, the program loads the UI from the Vite dev server).
cargo build --release --features tauri/custom-protocol
cd ..

mkdir -p "$OUT"
cp src-tauri/target/release/PingTracer "$OUT/PingTracer"
echo
echo "Built $PWD/$OUT/PingTracer"
