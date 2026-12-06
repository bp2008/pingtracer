#!/usr/bin/env bash
# Builds PingTracer for Linux on the machine it runs on: Releases/linux-<arch>/PingTracer, one file with the user
# interface inside, and the zip to publish, Releases/<version>/PingTracer-<version>-linux-<x64|arm64>-desktop.zip.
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
# The platform's part of the zip's name, with the architecture named as on Windows.  Each platform's build script names
# its zip PingTracer-<version>-<platform>.zip, so that one release's folder holds every platform's zip, ready to upload.
# This build has the window ("desktop"), as against a build without one for servers ("headless").
case "$(uname -m)" in
	x86_64) ARCH=x64 ;;
	aarch64) ARCH=arm64 ;;
	*) ARCH="$(uname -m)" ;;
esac
PLATFORM="linux-$ARCH-desktop"
# The version is the one in src-tauri/Cargo.toml (the first line that begins with "version", in [package]).
VERSION="$(sed -n 's/^version *= *"\(.*\)".*/\1/p' src-tauri/Cargo.toml | head -n 1)"
[ -n "$VERSION" ] || { echo "Could not read the version from src-tauri/Cargo.toml"; exit 1; }
ZIP="Releases/$VERSION/PingTracer-$VERSION-$PLATFORM.zip"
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

# The zip keeps the file's permission to run.  Python's zipfile does as well, where zip is not installed.
mkdir -p "Releases/$VERSION"
rm -f "$ZIP"
if command -v zip >/dev/null; then
	(cd "$OUT" && zip -q -9 "$OLDPWD/$ZIP" PingTracer)
else
	(cd "$OUT" && python3 -m zipfile -c "$OLDPWD/$ZIP" PingTracer)
fi
echo
echo "Built $PWD/$OUT/PingTracer"
echo "  and $PWD/$ZIP"
