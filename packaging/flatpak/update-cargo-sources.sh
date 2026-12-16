#!/bin/sh
# Regenerates cargo-sources.json from Cargo.lock, so flatpak-builder can
# build offline. Run it after every change to Cargo.lock.
#
# Needs Python 3 with aiohttp and tomlkit (Fedora: python3-aiohttp
# python3-tomlkit; Debian: python3-aiohttp python3-tomlkit).
set -eu

# flatpak-builder-tools, pinned so an upstream change can't alter the output.
rev=9d86d336a39b9af38b86f114b6ce5820fe260f91
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

curl -sSfL -o "$tmp/flatpak-cargo-generator.py" \
    "https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/$rev/cargo/flatpak-cargo-generator.py"
python3 -I "$tmp/flatpak-cargo-generator.py" "$here/../../Cargo.lock" -o "$here/cargo-sources.json"
echo "Wrote $here/cargo-sources.json"
