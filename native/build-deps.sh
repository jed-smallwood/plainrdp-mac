#!/usr/bin/env bash
# Builds FreeRDP and OpenSSL as static libraries into native/deps, for the kind
# of Mac this runs on.
#
#   native/build-deps.sh
#
# Needs Apple's Command Line Tools and CMake 3.23 or newer (cmake.org has a
# download; it's found in /Applications). JOBS defaults to the number of CPUs.
# It runs at low priority, to leave the Mac usable.
set -euo pipefail

# Keep the versions in step with the Android app's.
FREERDP=3.35.1
FREERDP_SHA256=c9d237918f6ddb0823710ecb9e1e4ff3a4ccf6d0125a444dbf4dac7f0f20fbdb
OPENSSL=4.1.1
OPENSSL_SHA256=cb6a1080edd2f71fd0cf785d57df479fe67998aa166151f407cb50e50db8fc62
# The oldest macOS the app runs on.
export MACOSX_DEPLOYMENT_TARGET=14.0

fail() { echo "build-deps: $*" >&2; exit 1; }

[ "$(uname -s)" = Darwin ] || fail "this has to run on a Mac"
arch=$(uname -m)
case $arch in
    x86_64 | arm64) ;;
    *) fail "unknown processor: $arch" ;;
esac
xcrun --find clang >/dev/null 2>&1 || fail "install Apple's Command Line Tools: xcode-select --install"
export PATH="$PATH:/Applications/CMake.app/Contents/bin:$HOME/Applications/CMake.app/Contents/bin"
command -v cmake >/dev/null || fail "CMake isn't installed: https://cmake.org/download/"

here=$(cd "$(dirname "$0")" && pwd)
work="$here/.build"
dir="$work/$arch"
out="$here/deps"
jobs=${JOBS:-$(sysctl -n hw.ncpu)}
renice -n 10 $$ >/dev/null

# fetch <url> <sha256>: downloads into $work once, checked.
fetch() {
    local file="$work/${1##*/}"
    if [ ! -f "$file" ]; then
        curl -fsSL -o "$file.part.$$" "$1"
        mv "$file.part.$$" "$file"
    fi
    echo "$2  $file" | shasum -a 256 -c - >/dev/null || fail "${1##*/} isn't the file expected; delete it from $work to try again"
}

mkdir -p "$work"
fetch "https://github.com/openssl/openssl/releases/download/openssl-$OPENSSL/openssl-$OPENSSL.tar.gz" $OPENSSL_SHA256
fetch "https://github.com/FreeRDP/FreeRDP/releases/download/$FREERDP/freerdp-$FREERDP.tar.gz" $FREERDP_SHA256

rm -rf "$dir" "$out"
mkdir -p "$dir" "$out"
tar xzf "$work/openssl-$OPENSSL.tar.gz" -C "$dir"
tar xzf "$work/freerdp-$FREERDP.tar.gz" -C "$dir"
patch -s -p1 -d "$dir/freerdp-$FREERDP" <"$here/freerdp.patch"

echo "== OpenSSL $OPENSSL for $arch"
(
    set -e
    cd "$dir/openssl-$OPENSSL"
    ./Configure "darwin64-$arch-cc" no-shared no-tests no-apps no-docs no-engine \
        --prefix="$out" --libdir=lib --openssldir=/nonexistent
    make -j"$jobs" build_libs
    make install_dev
) >"$dir/openssl.log" 2>&1 || { tail -40 "$dir/openssl.log" >&2; fail "OpenSSL didn't build; see $dir/openssl.log"; }

# Homebrew's and MacPorts' libraries are ignored: the app has to run on Macs
# without them.
echo "== FreeRDP $FREERDP for $arch"
(
    set -e
    cmake -S "$dir/freerdp-$FREERDP" -B "$dir/freerdp" -G "Unix Makefiles" \
        -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF \
        -DCMAKE_OSX_ARCHITECTURES="$arch" \
        -DCMAKE_OSX_DEPLOYMENT_TARGET=$MACOSX_DEPLOYMENT_TARGET \
        -DCMAKE_INTERPROCEDURAL_OPTIMIZATION=OFF \
        -DCMAKE_IGNORE_PREFIX_PATH="/usr/local;/opt/homebrew;/opt/local" \
        -DCMAKE_INSTALL_PREFIX="$out" -DCMAKE_INSTALL_LIBDIR=lib \
        -DOPENSSL_ROOT_DIR="$out" -DOPENSSL_USE_STATIC_LIBS=ON \
        -DWITH_CLIENT_COMMON=ON -DWITH_CLIENT=OFF -DWITH_CLIENT_SDL=OFF \
        -DWITH_SERVER=ON -DWITH_SHADOW=OFF -DWITH_PROXY=OFF -DWITH_PLATFORM_SERVER=OFF \
        -DWITH_SAMPLE=OFF -DWITH_MANPAGES=OFF \
        -DWITH_WINPR_TOOLS=OFF -DBUILD_TESTING=OFF \
        -DWITH_X11=OFF -DWITH_WAYLAND=OFF -DWITH_FUSE=OFF -DWITH_KRB5=OFF \
        -DWITH_PCSC=OFF -DWITH_SMARTCARD_EMULATE=OFF -DWITH_JSON_DISABLED=ON \
        -DWITH_FFMPEG=OFF -DWITH_SWSCALE=OFF -DWITH_OPENH264=OFF \
        -DWITH_APPLE_VIDEOTOOLBOX=ON -DWITH_MACAUDIO=ON \
        -DWITH_INTERNAL_RC4=ON -DWITH_INTERNAL_MD4=ON -DWITH_INTERNAL_MD5=ON \
        -DCHANNEL_URBDRC=OFF -DCHANNEL_RDPECAM=OFF -DCHANNEL_PRINTER=ON -DWITH_CUPS=ON \
        -DCHANNEL_SMARTCARD=OFF -DCHANNEL_TSMF=OFF -DCHANNEL_REMDESK=OFF \
        -DCHANNEL_AUDIN=ON -DWITH_VERBOSE_WINPR_ASSERT=OFF
    cmake --build "$dir/freerdp" --parallel "$jobs"
    cmake --install "$dir/freerdp"
) >"$dir/freerdp.log" 2>&1 || {
    grep -nE 'error|Error' "$dir/freerdp.log" | head -20 >&2
    tail -40 "$dir/freerdp.log" >&2
    fail "FreeRDP didn't build; see $dir/freerdp.log"
}
# The app has to carry these.
mkdir -p "$out/licenses"
cp "$dir/freerdp-$FREERDP/LICENSE" "$out/licenses/FreeRDP.txt"
cp "$dir/openssl-$OPENSSL/LICENSE.txt" "$out/licenses/OpenSSL.txt"
echo "== done: $out"
