#!/usr/bin/env bash
# Puts build/PlainRDP.app in a disk image, build/PlainRDP.dmg, beside a link to
# the Applications folder to drag it to. Run bundle.sh first.
set -euo pipefail
cd "$(dirname "$0")/.."

app=build/PlainRDP.app
dmg=build/PlainRDP.dmg
work=$(mktemp -d)
trap 'hdiutil detach -quiet "$work/mounted" 2>/dev/null || true; rm -rf "$work"' EXIT
mkdir "$work/files" "$work/mounted"
ditto "$app" "$work/files/PlainRDP.app"
ln -s /Applications "$work/files/Applications"

# macOS sometimes says "Resource busy" while it's still looking at the new files.
for try in 1 2 3; do
    hdiutil create -quiet -ov -volname PlainRDP -srcfolder "$work/files" \
        -fs HFS+ -format UDZO "$dmg" && break
    [ "$try" -lt 3 ] || exit 1
    sleep 5
done

# What people get has to be whole.
hdiutil attach -quiet -readonly -nobrowse -mountpoint "$work/mounted" "$dmg"
codesign --verify --deep --strict "$work/mounted/PlainRDP.app"
diff -r "$app" "$work/mounted/PlainRDP.app"
[ "$(readlink "$work/mounted/Applications")" = /Applications ]
"$work/mounted/PlainRDP.app/Contents/MacOS/plainrdp" --version
echo "$dmg"
