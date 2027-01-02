<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/branding/PlainRDP-Dark.svg">
    <img src="docs/branding/PlainRDP-Light.svg" width="360" alt="PlainRDP">
  </picture>
</h1>

<p align="center">
  <b>Remote desktop for the Mac that feels like a Mac app.</b><br>
  Type a computer's name, sign in, and use it with the shortcuts you know.
</p>

PlainRDP is for connecting to Windows PCs, GNOME Remote Desktop and other RDP
servers. [FreeRDP](https://www.freerdp.com/) does the hard part; this puts a
plain, native app around it. There are apps for
[Linux](https://github.com/jed-smallwood/plainrdp) and
[Android tablets](https://github.com/jed-smallwood/plainrdp-android) too.

> [!NOTE]
> This is early work, and hasn't been used much with real computers yet. See
> [what's next](#whats-next).

## What it does

- **Mac shortcuts work.** Cmd+C copies in the remote desktop, Cmd+Z undoes, and
  Option+Left moves by a word.
- **Sharp on Retina displays.** The remote desktop follows the window's size and
  your display's scale.
- **Copy and paste.** Text, pictures and files go both ways. The computer gets what
  you copied only when you paste it there.
- **Your connections, one click away.** Give each a picture or a colour, and
  import the `.rdp` files you have.
- **Tabs, and an Overview.** Each session has a tab in the title bar, underlined in
  its connection's colour, and the Overview shows them all live. Drag a tab out for
  a window of its own.
- **All your displays.** The remote desktop can fill every display, each with its own
  size and sharpness, and go back into its tab after.
- **Passwords where they belong.** In your keychain, 1Password or Proton Pass.
- **Your things there, if you want.** A connection can show your home folder as a
  drive, print on your printers, and use your microphone.
- **Your SSH keys, without copying them.** Git on a remote Linux computer can use
  this Mac's keys while you're connected. [More on that](#use-your-ssh-keys-remotely).
- **One crash doesn't take the rest.** Each session runs in its own process.
- **Comes back by itself.** If the connection drops, PlainRDP tries again.
- **Sound and smooth video.** You hear the computer on the Mac, and the Mac's own
  video decoder does the work.
- **Errors in plain words.** "Computer Not Found", not an error code, with
  Reconnect right there.

## Install

PlainRDP needs macOS 14 or newer.

1. Download the version for your Mac from
   [Releases](https://github.com/jed-smallwood/plainrdp-mac/releases). To see
   which that is, choose Apple menu › About This Mac.
   - **AppleSilicon** if it says Chip: Apple M1 or later
   - **Intel** if it says Processor: Intel
2. Open it, and drag PlainRDP onto the Applications folder beside it.
3. The first time you open it, macOS says it can't check the app, because it isn't
   notarized by Apple. Go to System Settings › Privacy & Security and click **Open
   Anyway**. On a Mac that your employer manages, ask them first.

Saved passwords belong to the exact version that saved them, also because of that.
After an update, macOS asks for each one the first time: choose **Always Allow**.

## In a session

| On the Mac | In the session |
| --- | --- |
| Cmd+C, Cmd+V, Cmd+Z and most others | Ctrl+C, Ctrl+V, Ctrl+Z… |
| Control | Ctrl |
| Option | Alt; the right one is AltGr |
| Control+Cmd and a key | The Windows key and that key |
| Cmd+Left, Cmd+Right | Start and end of the line |
| Cmd+Up, Cmd+Down | Start and end of the document |
| Option+Left, Option+Right | A word back and forward |
| Cmd+click | Ctrl+click |
| Control+click | Right-click |

- Cmd+Q, W, H, M and comma stay the Mac's own. Control+Cmd+F is full screen.
- In full screen there's only the desktop. Leaving it puts the session back in its tab.
- View › Use All Displays fills them all, and Control+Cmd+F leaves. To open a
  connection that way, choose **Full Screen on All Displays** under Edit
  Connection › Display.
- Control+Cmd+O shows the Overview. Cmd+Shift+[ and ] go to the tab beside.
- Option+Cmd+L types a user name and password into a login screen, if the
  connection has a desktop login.
- **In a Linux terminal, use Cmd+Shift+C to copy.** Cmd+C arrives as Ctrl+C, which
  stops the running program.
- Ctrl+Alt+Del and the Windows key by itself are in the Session menu.

If something goes wrong, Show Log opens the session's log, which is in
`~/Library/Logs/PlainRDP`. It can contain names of computers and users, so look
through it before you share it.

## Use your SSH keys remotely

With **Edit Connection › Advanced › SSH keys** on, `git push` in the remote desktop
works without any key or password manager there. PlainRDP runs `ssh` beside the
session and forwards an SSH agent from this Mac, which does the signing.

- It uses the keys in Proton Pass, 1Password (with its SSH agent turned on) and
  this Mac's own SSH agent, all together.
- The remote computer needs to run Linux and an SSH server that allows agent
  forwarding (most do). PlainRDP signs in with your own SSH setup if it can, and
  otherwise with the connection's desktop login or a password it asks for.
- It looks for that server at the computer's own address, on SSH's usual port.
  If it's elsewhere, enter an address, a port, both (`r2d2:2222`), or a name from
  your `~/.ssh/config` under **SSH address**.
- The first time, it asks to add `~/.ssh/plainrdp.conf` there and a line for it
  at the top of `~/.ssh/config`. They only matter while you're connected, and
  only for sign-ins as `git`, as Git hosts use.
- PlainRDP shows a message each time a key is used, saying which computer, which
  key and what for. It doesn't ask first, so while you're connected, programs in
  your account there and the computer's administrators can use your keys too.
  Leave this off for computers you don't trust with that.

## What's next

- A notarized release

## Build

You need a Mac with [Rust](https://rustup.rs/), [CMake](https://cmake.org/download/)
and Apple's Command Line Tools (`xcode-select --install`). It builds for the kind
of Mac it's on:

```sh
git clone https://github.com/jed-smallwood/plainrdp-mac.git
cd plainrdp-mac
native/build-deps.sh   # FreeRDP and OpenSSL, once; takes a few minutes
packaging/bundle.sh    # makes build/PlainRDP.app
packaging/dmg.sh       # puts it in build/PlainRDP.dmg, if you want one
```

[DESIGN.md](DESIGN.md) explains how it's put together and why.

## License

[MIT](LICENSE). The app also contains FreeRDP and OpenSSL, which are under the
Apache License 2.0.
