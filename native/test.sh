#!/usr/bin/env bash
# Builds session.c with the libraries from build-deps.sh, and runs test.c. Also
# builds the pretend computer that `cargo test` connects to, .build/test-server.
set -euo pipefail
cd "$(dirname "$0")"
export MACOSX_DEPLOYMENT_TARGET=14.0
test=.build/test
mkdir -p .build

frameworks=()
for f in AppKit ApplicationServices AudioToolbox AVFoundation Carbon CoreAudio CoreFoundation CoreMedia \
    CoreVideo Foundation IOKit UniformTypeIdentifiers VideoToolbox; do
    frameworks+=(-framework "$f")
done
common=(-std=gnu11 -O1 -Wall -Wextra -Werror -Wno-deprecated-declarations
    -isystem deps/include/freerdp3 -isystem deps/include/winpr3)
core=(deps/lib/libfreerdp3.a deps/lib/libwinpr3.a deps/lib/libssl.a deps/lib/libcrypto.a
    "${frameworks[@]}" -lz -lcups)
xcrun clang "${common[@]}" test.c session.c deps/lib/libfreerdp-client3.a "${core[@]}" -o $test
xcrun clang "${common[@]}" test-server.c deps/lib/libfreerdp-server3.a "${core[@]}" -o .build/test-server

# Everything it loads has to come with macOS.
otool -L $test
if otool -L $test | tail -n +2 | grep -vE '^[[:space:]]+(/usr/lib|/System/Library)/'; then
    echo "FAILED: it needs libraries that don't come with macOS" >&2
    exit 1
fi
otool -l $test | grep -A3 LC_BUILD_VERSION | grep -q 'minos 14.0' || {
    echo "FAILED: it isn't built for macOS 14.0" >&2
    exit 1
}
./$test
