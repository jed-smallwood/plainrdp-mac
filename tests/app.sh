#!/usr/bin/env bash
# Opens build/PlainRDP.app on this Mac's screen, connects to a pretend computer
# with a saved connection, and takes pictures. Only for GitHub's Macs: it uses a
# keychain of its own as the default one.
#
#   tests/app.sh FOLDER-FOR-PICTURES
set -euo pipefail
cd "$(dirname "$0")/.."
if [ -z "${GITHUB_ACTIONS:-}" ]; then
    echo "This changes the default keychain, so it only runs on GitHub's Macs." >&2
    exit 1
fi
shots=$1
mkdir -p "$shots"
dir=$(mktemp -d)
export PLAINRDP_DATA_DIR="$dir/data"
connections="$PLAINRDP_DATA_DIR/connections"
mkdir -p "$connections"
port=13391
# Only this copy of the app is ended, not one that's in use.
app="$PWD/build/PlainRDP.app/"

clean_up() {
    pkill -f "$app" || true
    [ -z "${server:-}" ] || kill "$server" || true
    cp "$HOME/Library/Logs/PlainRDP/"*.log "$dir/server.log" "$shots/" 2>/dev/null || true
}
trap clean_up EXIT

/usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=localhost \
    -keyout "$dir/key.pem" -out "$dir/cert.pem" 2>/dev/null
native/.build/test-server $port "$dir/cert.pem" "$dir/key.pem" >"$dir/server.log" 2>&1 &
server=$!

# connection NAME COMPUTER ID COLOR
connection() {
    printf 'full address:s:%s\r\nusername:s:me\r\nx-plainrdp certificates:s:ignore\r\nx-plainrdp id:s:%s\r\nx-plainrdp color:s:%s\r\n' \
        "$2" "$3" "$4" >"$connections/$1.rdp"
}
connection "Test Computer" 127.0.0.1:$port test-1 teal
connection "Build Server" 127.0.0.1:1 test-2 orange
connection "Office" office.example.com test-3 purple
connection "Shares Keys" localhost:$port test-4 pink
printf 'x-plainrdp ssh keys:i:1\r\n' >>"$connections/Shares Keys.rdp"

# macOS asks before one program gets a password that another saved. This says that
# this copy of the app may have it, which takes the keychain's password.
keychain="$dir/test.keychain-db"
security create-keychain -p test "$keychain"
security unlock-keychain -p test "$keychain"
security list-keychains -d user -s "$keychain"
security default-keychain -d user -s "$keychain"
for computer in 127.0.0.1 localhost; do
    security add-generic-password -s PlainRDP -a "me@$computer:$port" -w secret -A "$keychain"
done
cdhash=$(codesign -dvvv build/PlainRDP.app 2>&1 | sed -n 's/^CDHash=//p')
security set-generic-password-partition-list -s PlainRDP -S "apple-tool:,apple:,cdhash:$cdhash" -k test \
    "$keychain" >/dev/null

shot() { screencapture -x "$shots/$1.png" || true; }
wait_for() {
    for _ in $(seq 40); do
        grep -q "$1" "$dir/server.log" && return
        sleep 0.5
    done
    echo "FAILED: the computer never said: $1" >&2
    cat "$dir/server.log" >&2
    shot failed
    exit 1
}
# menu MENU ITEM; not every Mac lets a script do this.
menu() {
    osascript -e "tell application \"System Events\" to tell process \"plainrdp\" to click menu item \"$2\" of menu \"$1\" of menu bar 1" \
        >/dev/null || echo "couldn't choose $1 > $2"
    sleep 2
}
press() { osascript -e "tell application \"System Events\" to $1" >/dev/null || echo "couldn't: $1"; sleep 1; }

open -n build/PlainRDP.app --env PLAINRDP_DATA_DIR="$PLAINRDP_DATA_DIR"
sleep 4
shot library
pgrep -f "$app" >/dev/null
pkill -f "$app"
sleep 1

open -n build/PlainRDP.app --env PLAINRDP_DATA_DIR="$PLAINRDP_DATA_DIR" --args "Test Computer"
# With the password from the keychain.
wait_for 'connected .* user "me" .* password right'
sleep 2
shot session
menu Window Overview
shot overview
press 'keystroke "l" using command down'
press 'keystroke "127.0.0.1:1"'
press 'key code 36'
sleep 2
shot tabs
# windows NUMBER: how many there should be.
windows() {
    local count
    count=$(osascript -e 'tell application "System Events" to count windows of process "plainrdp"') || return 0
    [ "$count" = "$1" ] && return
    echo "FAILED: there are $count windows, not $1" >&2
    shot failed
    exit 1
}
windows 1
menu Window "Show Previous Tab"
menu Session "Move to New Window"
shot own-window
windows 2
# Closing it puts the session back in a tab.
menu File "Close Tab"
windows 1
shot back-in-a-tab
# Full screen is a window of its own, and the tab comes back after it.
press 'keystroke "f" using {command down, control down}'
sleep 3
shot full-screen
press 'keystroke "f" using {command down, control down}'
sleep 3
windows 1
shot after-full-screen
# drag X Y TO-X TO-Y
drag() {
    osascript -l JavaScript "$dir/drag.js" "$@" || echo "couldn't drag"
    sleep 2
}
cat >"$dir/drag.js" <<'JS'
ObjC.import("CoreGraphics");
function run(args) {
    const [x, y, toX, toY] = args.map(Number);
    const post = (kind, x, y) => {
        $.CGEventPost($.kCGHIDEventTap, $.CGEventCreateMouseEvent($(), kind, $.CGPointMake(x, y), 0));
        delay(0.05);
    };
    post($.kCGEventMouseMoved, x, y);
    post($.kCGEventLeftMouseDown, x, y);
    for (let i = 1; i <= 20; i++)
        post($.kCGEventLeftMouseDragged, x + ((toX - x) * i) / 20, y + ((toY - y) * i) / 20);
    post($.kCGEventLeftMouseUp, toX, toY);
}
JS
# Where the two tabs are, which depends on the screen.
read -r left top width < <(osascript -e 'tell application "System Events" to tell window 1 of process "plainrdp"
    set {x, y} to position
    set {w, h} to size
    return (x as text) & " " & y & " " & w
end tell') || true
tabs=$((left + 313)) room=$((width - 364)) row=$((top + 25))
first=$((tabs + room / 4)) second=$((tabs + room * 3 / 4))
drag $first $row $second $row
shot dragged-along
windows 1
drag $second $row $second $((row + 250))
shot dragged-out
windows 2
menu File "Close Tab"
windows 1
menu Window Overview
shot overview-two
menu File "New Connection…"
shot editor
press 'tell process "plainrdp" to click radio button "Advanced" of tab group 1 of sheet 1 of window 1'
shot editor-advanced
press 'key code 53'
# There are no keys here, which it has to say.
press 'keystroke "l" using command down'
press 'keystroke "Shares Keys"'
press 'key code 36'
sleep 3
shot keys
pgrep -f "$app" >/dev/null
pkill -f "$app"
sleep 1

# In the dark, with a picture, and only avatars in the sidebar.
osascript -e 'tell application "System Events" to tell appearance preferences to set dark mode to true' || true
picture=$(find "/System/Library/Desktop Pictures" -maxdepth 1 -name "*.heic" | sort | head -1)
[ -z "$picture" ] || sips -s format jpeg -Z 1600 "$picture" --out "$PLAINRDP_DATA_DIR/overview-background.jpg" >/dev/null
open -n build/PlainRDP.app --env PLAINRDP_DATA_DIR="$PLAINRDP_DATA_DIR" --args "Build Server"
sleep 5
shot dark-error
press 'keystroke "l" using command down'
press 'keystroke "Test Computer"'
press 'key code 36'
sleep 3
shot dark-session
menu Window Overview
shot dark-overview
menu View "Show Only Avatars"
shot dark-avatars
pgrep -f "$app" >/dev/null
echo "the app works"
