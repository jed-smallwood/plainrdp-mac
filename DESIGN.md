# Design

Milestones 1 to 4 are written and tested against a pretend computer on GitHub's
Macs, but not yet used with a real one.
"Proposed" and "To check" mark what isn't settled.

## Goal

PlainRDP for the Mac: an app that looks and behaves like it belongs there, not
a Linux app that happens to run. It should feel right with the Mac's own
shortcuts, trackpad, full screen and Keychain.

## Decisions

- **Native interface: AppKit, from Rust.** The Mac's own windows, menus, buttons
  and tabs, through the `objc2` crates. Not the Linux app's GTK, which would look
  out of place.
- **Rust and a little C, no Swift.** The Linux app's messages, session process,
  profiles and password managers can be adapted rather than rewritten, and most
  mistakes show up in `cargo check` on Linux. The cost: forms take more code than
  in SwiftUI, and calling AppKit takes some `unsafe`. What only SwiftUI can do,
  such as desktop widgets, would need some Swift.
- **One window, like the Linux app.** The sidebar stays beside the sessions, whose
  tabs are in the title bar, each with a line in its connection's colour. AppKit's
  own window tabs can't share a sidebar or have such a line, so these are drawn by
  the app (`tabs.rs`). A tab can become a window of its own and come back, and full
  screen shows only the desktop.
- **System colours.** Avatars, lines and buttons use the Mac's own colours, which
  follow light, dark and the accent colour. The names in the files are Linux's.
- **Mac habits win.** Where the Mac and the remote computer disagree, the user's
  hands are on a Mac: copy is Cmd+C. See [Keyboard](#keyboard).
- **Each session is its own process**, as on Linux, so a crash in FreeRDP ends
  only that session. See [Session processes](#session-processes).
- **Apple Silicon is what people will use; Intel is for development.** They're
  separate builds, each made on its own kind of Mac. A single universal app can
  come later.
- **macOS 14 or newer.** The development Mac runs 14. Newer looks and features
  are extras, used only where they exist.
- **Self-contained.** FreeRDP and OpenSSL are built from source and linked into
  the app. No Homebrew, for building or for running.

### Proposed

- **Separate from the Linux and Android apps**, as those are from each other.
  Useful code is copied once and then diverges.
- **Cargo, not an Xcode project.** It builds with only Rust, CMake and Apple's
  Command Line Tools, over SSH. `packaging/bundle.sh` puts the `.app` together.
- **Bundle ID `io.github.jed-smallwood.plainrdp`.** With a hyphen: unlike
  Android's, it can't contain an underscore.
- **Looks like PlainRDP.** Logo, icon and colours come from the brand kit
  (`PlainRDP-Assets`), text in the system font.

## Parts

| Part | Where | Starts from |
| --- | --- | --- |
| FreeRDP and OpenSSL, as static libraries | `native/build-deps.sh` | Android's script |
| One session over libfreerdp | `native/session.c`, `session.h` | Android's |
| A session's process: runs `session.c`, talks to the app | `src/session.rs`, `native.rs` | Linux's `helper.rs` |
| Messages between the two; the picture's shared memory | `src/ipc.rs`, `frame.rs` | Linux's |
| What the keyboard does | `src/keys.rs` | New |
| How a session ended, in words | `src/ending.rs` | Android's |
| Saved connections, as `.rdp` files; FreeRDP's arguments | `src/profile.rs`, `args.rs` | Linux's |
| 1Password and Proton Pass | `src/managers.rs` | Linux's |
| Sharing SSH keys; its window side | `src/sshkeys/`, `src/app/keys.rs` | Linux's |
| Pictures from Windows' clipboard | `src/dib.rs`, `picture.rs` | Android's |
| Menus, and starting up | `src/app/mod.rs` | New |
| The main window, its tabs and the Overview | `src/app/library.rs`, `tabs.rs`, `overview.rs` | New, after Linux's |
| Editing a connection | `src/app/editor.rs` | New, after Linux's |
| Keychain; the clipboard | `src/app/keychain.rs`, `clipboard.rs` | New |
| A computer to test with | `native/test-server.c`, `tests/` | New |
| The app's end of a session's process | `src/app/connection.rs` | Linux's `session.rs` |
| A session, in a tab or window; its page and questions | `src/app/window.rs`, `page.rs`, `prompts.rs` | New |
| On all displays: where each goes; their windows | `src/displays.rs`, `src/app/window/spread.rs` | New |
| A session's screen, keys and mouse | `src/app/view.rs`, an `NSView` | New |
| The `.app` bundle | `packaging/` | New |

### Why Android's session layer

The Linux app's `session.c` relies on Rust for input and clipboard pictures,
and on FUSE for files. Android's has its own input queue that any thread can
use, and reconnects by itself. It also deals with GNOME Remote Desktop handing
a connection over after sign-in, through `freerdp.patch`.

What changed in it: logging, Mac key codes instead of Linux's, and pixels in the
order the Mac draws them. From `freerdp.patch`, only the part about reconnecting
is kept.

## How it should work

- The desktop follows the window's size in real pixels, and the scale sent to
  the server follows the display's, so Retina is sharp.
- Certificate and sign-in prompts hold up the session's process until answered,
  never the app.
- Passwords go into FreeRDP's settings or its prompt, never on a command line,
  and never into a log.
- H.264 is decoded by the Mac's own decoder, and sound played, by FreeRDP itself
  (`WITH_APPLE_VIDEOTOOLBOX`, `WITH_MACAUDIO`). If the decoder fails, the session
  connects again without H.264.

### Session processes

The app runs itself again as `plainrdp --session`, once per session, as on Linux:

- Messages are lines of JSON: the app writes to its standard input and it answers
  on standard output. What it writes to standard error is the session's log.
- Passwords go through that pipe, never on the command line.
- Pixels don't. The session's process copies each changed area into POSIX shared
  memory and says where; the app shows it, scaled by the GPU. If copying is too
  slow, `IOSurface` lets both processes and the GPU share one buffer.
- It ends when its standard input closes, so none outlive the app, even if the
  app crashes. If FreeRDP hangs, it's gone within five seconds.
- If it dies without saying why, the app says the session crashed and offers to
  reconnect.
- It has no Dock icon or windows.

To check: that prompts for permission, such as for the local network, name
PlainRDP and are asked once, not per process.

### All displays

A Mac window can't span displays, so each display gets a full-screen window.
They show parts of one picture, as the computer has one desktop that's as big as
all of them.

- `src/displays.rs` turns the Mac's arrangement, in points, into the computer's, in
  pixels. Beside a Retina display, things can't all keep their places. If they
  would overlap, they go in a row.
- The displays go with the connection for servers that can't change them later, and
  through display control whenever they change. A server that can't have as many gets
  the primary one.
- Until the computer's desktop has the right size, all of it is in the main window.
- macOS takes its time over full screen, so `src/app/window/spread.rs` does one
  window after the other.
- The windows take turns having the keyboard, as the mouse goes from one to the next.
- It needs "Displays have separate Spaces", which macOS has on by default.

`tests/app.sh` adds a display with an undocumented part of macOS, as GitHub's Macs
have one.

### Keyboard

Keys go by position, so the remote computer's layout applies. Modifiers follow the
Mac:

| On the Mac | In the session |
| --- | --- |
| Cmd+C, V, X, Z, A, S, F and other keys | Ctrl with that key |
| Control | Ctrl |
| Option | Alt; the right one is AltGr |
| Cmd+Q, H, M, W and comma | Nothing: the app's own, as in any Mac app |

- Cmd by itself sends nothing. Only when another key comes is Ctrl pressed around
  it, so letting go of Cmd doesn't open the Start menu. The left Option key waits
  in the same way, so tapping it doesn't open an Alt menu.
- That leaves no key for Win: Control+Cmd acts as Win, and the Session menu has
  the Windows key and Ctrl+Alt+Del. Control+Cmd+F is the Mac's full screen.
- Cmd+click is Ctrl+click, and Control+click is a right click.
- Terminals are the catch. In a Linux one, Ctrl+C stops the program, and copy is
  Ctrl+Shift+C, so there Cmd+C interrupts. The app can't tell what has the focus
  on the remote computer. Cmd+Shift+C arrives as Ctrl+Shift+C and does copy.
- To judge once it runs: Cmd+Left and Right as Home and End, Cmd+Up and Down as
  Ctrl+Home and Ctrl+End, Option+Left, Right and Delete as Ctrl with those.
- `keys.rs` decides all this, and its tests run anywhere. The session's process
  only gets the resulting keys.
- macOS keeps some shortcuts, such as Cmd+Tab and Cmd+Space. Capturing them
  would need the Accessibility permission. Do without at first.
- The Mac sends no key-up for most keys while Command is held, so the view has
  to release them itself or they stick. It must also release everything when it
  loses the focus.
- Caps Lock comes as a change of state, not a press and a release.

### Connections

One `.rdp` file each, as on Linux, in
`~/Library/Application Support/PlainRDP/connections`. Settings that only the Linux
app has are kept when a file is saved here. Passwords are never in the files.

A file opened from the Finder is added but not connected to, since it could come
from anyone.

### Copy and paste

Text and pictures, as on Android. The computer is told only what kind of thing there
is, and gets it when somebody pastes. The session's process, not the app, reads
pictures from the computer, as they're the riskiest thing it sends. The Mac doesn't announce clipboard changes, so
the app checks `NSPasteboard`'s change count while a session is in front.

Files go through FreeRDP's own support for the Mac's pasteboard
(`WITH_CLIPRDR_FILE_APPLE`), so no FUSE is needed. That works on the pasteboard
from the session's process, but only when the app says so, as the app decides whose
copy counts. The computer's files are empty stand-ins until something such as the
Finder reads them. They're gone when the session ends.

### SSH keys

As on Linux: `ssh` runs beside a session and forwards an agent of PlainRDP's own,
which only lists keys and signs, and reports each use. Threads wait where Linux has
async code. On the Mac:

- The sockets are in the user's temporary folder, which others can't open. macOS
  takes paths of up to 103 bytes, so their names are short.
- Nothing like Linux's `PR_SET_PDEATHSIG` ends Proton Pass's agent if PlainRDP
  crashes. A small shell script around it does, when its input closes.
- An SSH password is kept with its account, and isn't sent to another.

`tools/test-ssh-keys.sh` tests it against a real SSH server, also on Linux.

## Building

```sh
native/build-deps.sh   # once: FreeRDP and OpenSSL
packaging/bundle.sh    # build/PlainRDP.app
```

Without a Mac, `cargo test` runs the tests that don't need one, and
`cargo clippy --target aarch64-apple-darwin` checks the rest. GitHub builds and
tests every pull request on both kinds of Mac, and keeps the app it made.

To release: set the version in `Cargo.toml`, merge, and push a tag such as
`v0.1.0` on `main`. GitHub then drafts a release with both apps attached.

`plainrdp NAME` connects at once. Logs are in `~/Library/Logs/PlainRDP`.

## Milestones

1. **Connect.** `build-deps.sh` works on Intel. One plain window: computer name,
   sign-in and certificate prompts, and a live desktop with mouse and keyboard,
   in a process of its own.
   Tested against GNOME Remote Desktop, sign-in handover included.
2. **Runs elsewhere.** GitHub builds it for Apple Silicon, and it opens and
   performs well on such a Mac.
3. **Keep.** Saved connections, Keychain, text and picture clipboard,
   reconnecting, sound, full screen.
4. **PlainRDP.** Tabs, the Overview, avatars, the brand kit.
5. **Release.** Signing, notarization, a disk image.

Milestones 1 and 2 decide whether the rest is worth building. Milestone 1 has no
saved anything: nothing to migrate if it's thrown away.


## Signing

- Apple Silicon runs only signed code, but a free ad hoc signature is enough.
- Without notarization, which needs Apple's paid developer account, macOS blocks
  a downloaded app the first time. The user can allow it in System Settings,
  unless the Mac is managed and its owner forbids it.
- Milestones 1 to 4 don't need the account.

## Open questions

- Newer macOS asks before an app may reach the local network. What must the
  bundle declare, and does an ad hoc signature make it ask again after updates?
