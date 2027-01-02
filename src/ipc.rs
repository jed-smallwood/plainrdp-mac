//! Messages between the app and a session's process, one JSON object per
//! line: the app writes to its stdin, and it replies on a private copy of its
//! stdout. Frames don't travel here: they're in shared memory (`frame.rs`),
//! and only which part changed is said.

use serde::{Deserialize, Serialize};

/// App → session.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum ToSession {
    /// First message: FreeRDP's arguments, without argv[0].
    Start {
        args: Vec<String>,
        /// What the desktop is on, if that's several displays.
        #[serde(default)]
        displays: Vec<Display>,
    },
    /// A Mac virtual key code.
    Key {
        code: u16,
        down: bool,
        repeat: bool,
    },
    /// Which locks are on (RDP's `KBD_SYNC_*`).
    Locks {
        flags: u32,
    },
    /// RDP's pointer flags, and where on the desktop. `ext` for buttons 4 and 5.
    Mouse {
        flags: u16,
        x: u16,
        y: u16,
        ext: bool,
    },
    /// The displays that the desktop is to be on. A window is one too.
    LayOut {
        displays: Vec<Display>,
    },
    /// Answer to `Cert`: 1 accept and remember, 2 accept once, 0 refuse.
    CertReply {
        accept: u32,
    },
    /// Answer to `Auth`; `ok: false` cancels.
    AuthReply {
        ok: bool,
        username: String,
        password: String,
        domain: String,
    },
    /// What the Mac's clipboard holds now.
    Offer {
        text: bool,
        picture: bool,
        files: bool,
    },
    /// Put the files that were copied on the computer on the Mac's clipboard.
    /// Answered with `TookFiles`.
    TakeFiles,
    /// Answer to `WantPaste`: see `Clip`. None if there's nothing.
    Paste {
        id: u32,
        data: Option<String>,
    },
    /// Type this, and maybe Enter; but nothing at all if some of it, or of
    /// `also`, can't be typed.
    Type {
        text: String,
        enter: bool,
        also: String,
    },
    Disconnect,
}

/// Session → app.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum FromSession {
    /// The desktop is in a new piece of shared memory (BGRX).
    Surface {
        name: String,
        width: u32,
        height: u32,
        stride: u32,
    },
    /// Some of it changed.
    Dirty,
    /// Also after connecting again.
    Connected,
    /// The connection was lost, and it's trying again.
    Reconnecting,
    Pointer(Pointer),
    Cert(Cert),
    Auth {
        username: String,
        domain: String,
    },
    /// Something was copied on the computer.
    Copied {
        clip: Clip,
        data: String,
    },
    /// `TakeFiles` is done. This is the Mac's clipboard's change count after it, or
    /// None if it failed.
    TookFiles {
        count: Option<isize>,
    },
    /// Someone pastes there. Answered with `Paste`.
    WantPaste {
        id: u32,
        clip: Clip,
    },
    /// Something to type can't be.
    CantType,
    /// The session is over. Names are FreeRDP's, such as
    /// "ERRCONNECT_LOGON_FAILURE" and "ERRINFO_LOGOFF_BY_USER".
    Ended {
        error: String,
        info: String,
    },
    /// The arguments were refused before connecting.
    BadArgs,
}

/// A place for the desktop, in pixels. The primary one is at 0, 0. The scale is in
/// percent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Display {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale: u32,
    pub primary: bool,
}

/// What's on a clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Clip {
    /// With the Mac's line endings.
    Text,
    /// In base64.
    Png,
    /// To the computer, their URLs, each ended by CR LF. From it there's no data:
    /// see `TakeFiles`.
    Files,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "shape")]
pub enum Pointer {
    Arrow,
    Hidden,
    /// BGRA, not premultiplied, in base64; and the spot that points.
    Image {
        width: u32,
        height: u32,
        x: u32,
        y: u32,
        data: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cert {
    pub host: String,
    pub port: u16,
    pub common_name: String,
    pub issuer: String,
    pub fingerprint: String,
    /// Another certificate was remembered for this computer.
    pub changed: bool,
    pub old_fingerprint: String,
    /// It's for another name than the one connected to.
    pub mismatch: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_trip() {
        let image = Pointer::Image {
            width: 1,
            height: 1,
            x: 0,
            y: 0,
            data: "AAAAAA==".into(),
        };
        for msg in [
            FromSession::Dirty,
            FromSession::Pointer(Pointer::Hidden),
            FromSession::Pointer(image),
        ] {
            let line = serde_json::to_string(&msg).unwrap();
            assert!(!line.contains('\n'));
            let back: FromSession = serde_json::from_str(&line).unwrap();
            assert_eq!(format!("{msg:?}"), format!("{back:?}"));
        }
        // A password with a line break mustn't end the message early.
        let reply = ToSession::AuthReply {
            ok: true,
            username: "u".into(),
            password: "a\nb\"".into(),
            domain: String::new(),
        };
        assert!(!serde_json::to_string(&reply).unwrap().contains('\n'));
    }
}
