//! Shares the Mac's clipboard with the session in front: text, pictures and files.
//!
//! The computer is only told what there is. It's read when somebody pastes it
//! there, so what's copied for other apps, such as passwords, stays on the Mac.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardType, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString,
    NSPasteboardTypeTIFF,
};
use objc2_foundation::{NSArray, NSData, NSURL};

use super::window::{self, Session};
use super::{later, ui};
use crate::ipc::{Clip, ToSession};
use crate::picture;

/// The Mac doesn't say when something is copied, so it's looked at.
const LOOK: Duration = Duration::from_millis(400);
/// What's copied right before the user goes to another app still counts.
const GRACE: Duration = Duration::from_secs(3);
/// How long a session may take to put files on the clipboard.
const TAKING: Duration = Duration::from_secs(5);

/// A session's end of the clipboard.
#[derive(Default)]
pub struct Clipboard {
    /// The Mac's copy that the computer knows of, by its number.
    offered: Cell<Option<isize>>,
    looking: Cell<bool>,
    left: Cell<Option<Instant>>,
    /// Copied on the computer while its window wasn't in front, and the Mac's copy
    /// at the time.
    waiting: RefCell<Option<(Clip, String, isize)>>,
    /// What the computer was last given: the Mac's copy, and a hash.
    given: Cell<Option<(isize, u64)>>,
    /// The session is putting files on the Mac's clipboard, since then.
    taking: Cell<Option<Instant>>,
    /// The Mac's copy that is files of this session's computer.
    taken: Cell<Option<isize>>,
}

fn hash(data: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    data.hash(&mut hasher);
    hasher.finish()
}

/// The files on the clipboard, each URL ended by CR LF.
fn file_urls(board: &NSPasteboard) -> String {
    let mut list = String::new();
    for item in board.pasteboardItems().iter().flatten() {
        let url = item.stringForType(unsafe { NSPasteboardTypeFileURL });
        // The Finder's are file:///.file/id=…, which only macOS understands.
        let url = url.and_then(|u| NSURL::URLWithString(&u)).and_then(|u| u.filePathURL());
        if let Some(url) = url.and_then(|u| u.absoluteString()) {
            list += &format!("{url}\r\n");
        }
    }
    list
}

fn has(board: &NSPasteboard, kinds: &[&NSPasteboardType]) -> bool {
    board.availableTypeFromArray(&NSArray::from_slice(kinds)).is_some()
}

impl Clipboard {
    /// The session has connected: the computer knows nothing yet.
    pub fn connected(&self, session: &Session) {
        self.offered.set(None);
        self.waiting.take();
        self.look(session);
    }

    /// The session's window came to the front.
    pub fn arrived(&self, session: &Session) {
        self.left.set(None);
        if let Some((clip, data, count)) = self.waiting.take()
            && NSPasteboard::generalPasteboard().changeCount() == count
        {
            self.put(session, clip, &data);
        }
        self.look(session);
    }

    pub fn left(&self) {
        self.left.set(Some(Instant::now()));
    }

    /// Tells the computer what there is, if that changed, and looks again while the
    /// session is in front.
    fn look(&self, session: &Session) {
        if !session.is_in_front() || !session.shares_clipboard() {
            return;
        }
        let board = NSPasteboard::generalPasteboard();
        let count = board.changeCount();
        // The computer's own files are about to come, and mustn't be offered to it.
        let taking = self.taking.get().is_some_and(|since| since.elapsed() < TAKING);
        if !taking && self.offered.replace(Some(count)) != Some(count) {
            let (string, png, tiff, file) = unsafe {
                (
                    NSPasteboardTypeString,
                    NSPasteboardTypePNG,
                    NSPasteboardTypeTIFF,
                    NSPasteboardTypeFileURL,
                )
            };
            // Files come with their names as text, and pictures of their icons.
            let files = has(&board, &[file]);
            session.input(&ToSession::Offer {
                text: !files && has(&board, &[string]),
                picture: !files && has(&board, &[png, tiff]),
                files,
            });
        }
        if !self.looking.replace(true) {
            let id = session.id;
            later(LOOK, move || {
                if let Some(session) = window::find(id) {
                    session.clipboard.looking.set(false);
                    session.clipboard.look(&session);
                }
            });
        }
    }

    /// Someone pastes on the computer.
    pub fn wanted(&self, session: &Rc<Session>, id: u32, clip: Clip) {
        let reply = |data: Option<String>| session.input(&ToSession::Paste { id, data });
        if !session.is_in_front() || !session.shares_clipboard() {
            return reply(None);
        }
        let board = NSPasteboard::generalPasteboard();
        let count = board.changeCount();
        match clip {
            Clip::Text => {
                let text = board
                    .stringForType(unsafe { NSPasteboardTypeString })
                    .map(|s| s.to_string());
                if let Some(text) = &text {
                    self.given.set(Some((count, hash(text))));
                }
                reply(text);
            }
            Clip::Files => {
                let files = file_urls(&board);
                self.given.set(Some((count, hash(""))));
                reply((!files.is_empty()).then_some(files));
            }
            Clip::Png => {
                let png = board.dataForType(unsafe { NSPasteboardTypePNG });
                let Some(data) = png.or_else(|| board.dataForType(unsafe { NSPasteboardTypeTIFF })) else {
                    return reply(None);
                };
                // Large ones take a while.
                let (data, session) = (data.to_vec(), session.id);
                std::thread::spawn(move || {
                    let png = if picture::is_png(&data) {
                        Some(data)
                    } else {
                        picture::to_png(&NSData::with_bytes(&data))
                    };
                    let data = png.map(|p| BASE64.encode(p));
                    super::on_main(move || {
                        let Some(session) = window::find(session) else { return };
                        if let Some(data) = &data {
                            session.clipboard.given.set(Some((count, hash(data))));
                        }
                        session.input(&ToSession::Paste { id, data });
                    });
                });
            }
        }
    }

    /// Someone copied on the computer.
    pub fn copied(&self, session: &Session, clip: Clip, data: String) {
        if !session.shares_clipboard() {
            return;
        }
        let count = NSPasteboard::generalPasteboard().changeCount();
        // Some servers, such as xrdp, announce what they were just given as a copy
        // of their own. It mustn't replace the original.
        if self.given.get() == Some((count, hash(&data))) {
            return;
        }
        let just_left = self.left.get().is_some_and(|at| at.elapsed() < GRACE);
        if session.is_in_front() || just_left {
            self.put(session, clip, &data);
        } else {
            *self.waiting.borrow_mut() = Some((clip, data, count));
        }
    }

    /// The session has put files on the clipboard. None if it couldn't.
    pub fn took_files(&self, count: Option<isize>) {
        self.taking.set(None);
        if count.is_some() {
            self.offered.set(count);
            self.taken.set(count);
        }
    }

    /// The session is over, and its files can't be fetched any more.
    pub fn ended(&self) {
        let board = NSPasteboard::generalPasteboard();
        if self.taken.take() == Some(board.changeCount()) {
            board.clearContents();
        }
        self.taking.set(None);
        self.waiting.take();
    }

    fn put(&self, session: &Session, clip: Clip, data: &str) {
        if clip == Clip::Files {
            self.taking.set(Some(Instant::now()));
            return session.input(&ToSession::TakeFiles);
        }
        let board = NSPasteboard::generalPasteboard();
        let done = match clip {
            Clip::Text => {
                board.clearContents();
                board.setString_forType(&ui::text(data), unsafe { NSPasteboardTypeString })
            }
            Clip::Png => match BASE64.decode(data).ok().filter(|d| picture::is_png(d)) {
                Some(png) => {
                    board.clearContents();
                    board.setData_forType(Some(&NSData::with_bytes(&png)), unsafe { NSPasteboardTypePNG })
                }
                None => false,
            },
            Clip::Files => unreachable!("the session does it"),
        };
        if !done {
            eprintln!("plainrdp: couldn't put it on the clipboard");
        }
        // The computer still has it, perhaps with formatting.
        self.offered.set(Some(board.changeCount()));
    }
}
