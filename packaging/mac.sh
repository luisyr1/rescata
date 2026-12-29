#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
cargo build --locked --release
out=Rescata.app/Contents
mkdir -p "$out/MacOS" "$out/Resources"
cargo run --locked --release --example icon
cp target/Rescata.icns "$out/Resources/Rescata.icns"
cp packaging/Info.plist "$out/Info.plist"
mkdir -p "$out/Resources/licenses"
cp -f packaging/licenses/*.txt "$out/Resources/licenses/"
cp -f LICENSE "$out/Resources/LICENSE.txt"
chmod u+w "$out/Resources/LICENSE.txt"
cp target/release/rescata "$out/MacOS/Rescata"
codesign --force --sign - Rescata.app
codesign --verify --deep --strict Rescata.app
