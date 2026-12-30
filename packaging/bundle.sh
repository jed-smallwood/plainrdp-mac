#!/usr/bin/env bash
# Builds build/PlainRDP.app for the kind of Mac this runs on, signed only for
# itself ("ad hoc").
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build --release --locked
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
app=build/PlainRDP.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "${CARGO_TARGET_DIR:-target}/release/plainrdp" "$app/Contents/MacOS/"
sed "s/VERSION/$version/" packaging/Info.plist >"$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"
mkdir "$app/Contents/Resources/Licenses"
cp LICENSE "$app/Contents/Resources/Licenses/PlainRDP.txt"
cp native/deps/licenses/*.txt "$app/Contents/Resources/Licenses/"

icons=$(mktemp -d)/PlainRDP.iconset
mkdir "$icons"
for size in 16 32 128 256 512; do
    sips -z $size $size packaging/icon.png --out "$icons/icon_${size}x$size.png" >/dev/null
    sips -z $((size * 2)) $((size * 2)) packaging/icon.png --out "$icons/icon_${size}x$size@2x.png" >/dev/null
done
iconutil -c icns -o "$app/Contents/Resources/PlainRDP.icns" "$icons"
rm -r "$(dirname "$icons")"

codesign --force --sign - "$app"
codesign --verify --strict "$app"
echo "$app"
