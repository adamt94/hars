#!/bin/sh
# Build hars and prepare the same dashboard as the Docker image.
set -eu
cd "$(dirname "$0")/.."
cargo build --release --locked --target-dir target
mkdir -p target
tmp=$(mktemp -d target/native.XXXXXXXX)
trap 'rm -rf "$tmp"' EXIT

# Read the pins as data. Never execute the Dockerfile as shell code.
version=$(sed -n 's/^ARG FRONTEND_VERSION=//p' Dockerfile)
checksum=$(sed -n 's/^ARG FRONTEND_SHA256=//p' Dockerfile)
url=$(sed -n 's/^ARG FRONTEND_URL=//p' Dockerfile | sed "s/\${FRONTEND_VERSION}/$version/g")
[ -n "$version" ] && [ -n "$checksum" ] && [ -n "$url" ] || exit 1
echo "Downloading the Home Assistant dashboard"
curl -fL --progress-bar "$url" -o "$tmp/ui.whl"
if command -v sha256sum >/dev/null; then
    echo "$checksum  $tmp/ui.whl" | sha256sum -c -
else
    echo "$checksum  $tmp/ui.whl" | shasum -a 256 -c -
fi
unzip -q "$tmp/ui.whl" 'hass_frontend/*' -d "$tmp"
python3 scripts/patch_frontend_map.py "$tmp/hass_frontend"
if [ -e target/hars-frontend ]; then
    mv target/hars-frontend "$tmp/previous"
fi
mv "$tmp/hass_frontend" target/hars-frontend
echo 'Start hars with: HARS_FRONTEND=./target/hars-frontend ./target/release/hars'
