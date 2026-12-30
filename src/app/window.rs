//! A session's window: the desktop, or what's going on while there isn't one.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSButton, NSColor, NSFont, NSLayoutAttribute, NSStackView, NSTextAlignment, NSTextField,
    NSUserInterfaceLayoutOrientation, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{NSArray, NSNotification, NSObject, NSSize, NSString, NSURL, ns_string};

use super::connection::{self, Connection};
use super::view::DesktopView;
use super::{new_window, prompts};
use crate::ending::{self, Ending};
use crate::frame::Reader;
use crate::ipc::{FromSession, Pointer, ToSession};

/// How long the window has to keep its size before the desktop follows.
const RESIZE_DELAY: Duration = Duration::from_millis(300);
/// The least time between two pictures.
const FRAME_TIME: Duration = Duration::from_millis(8);
const MIN_SIDE: u32 = 200;
const MAX_SIDE: u32 = 8192;
const MAX_POINTER: u32 = 384;

thread_local! {
    /// The open windows, by number. Only on the main thread.
    static OPEN: RefCell<HashMap<u32, Rc<Session>>> = RefCell::default();
    static LAST: Cell<u32> = const { Cell::new(0) };
}

fn find(id: u32) -> Option<Rc<Session>> {
    OPEN.with_borrow(|open| open.get(&id).cloned())
}

pub struct Session {
    id: u32,
    host: String,
    window: Retained<NSWindow>,
    view: Retained<DesktopView>,
    status: Status,
    /// The window doesn't keep its delegate.
    _delegate: Retained<Delegate>,
    connection: RefCell<Option<Connection>>,
    /// Counts connections, to tell messages of an earlier one.
    attempt: Cell<u32>,
    connected: Cell<bool>,
    was_connected: Cell<bool>,
    /// The user refused the certificate or cancelled signing in, and knows why it
    /// ended.
    cancelled: Cell<bool>,
    picture: RefCell<Option<Reader>>,
    drawn: Cell<Option<Instant>>,
    /// The size last asked for, with the scale.
    asked: Cell<(u32, u32, u32)>,
    resizes: Cell<u32>,
    sheet: RefCell<Option<Retained<NSWindow>>>,
    username: RefCell<String>,
}

/// Opens a window and connects.
pub fn open(mtm: MainThreadMarker, host: &str) {
    let id = LAST.get() + 1;
    LAST.set(id);
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let window = new_window(mtm, NSSize::new(1280.0, 800.0), style);
    window.setTitle(&NSString::from_str(host));
    window.setContentMinSize(NSSize::new(480.0, 320.0));
    window.center();

    let content = window.contentView().expect("a window has a content view");
    let view = DesktopView::new(mtm, content.bounds());
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    content.addSubview(&view);
    let delegate = Delegate::new(mtm, id);
    let status = Status::new(mtm, &delegate, &content);
    window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

    let session = Rc::new(Session {
        id,
        host: host.to_string(),
        window,
        view,
        status,
        _delegate: delegate,
        connection: RefCell::default(),
        attempt: Cell::new(0),
        connected: Cell::new(false),
        was_connected: Cell::new(false),
        cancelled: Cell::new(false),
        picture: RefCell::default(),
        drawn: Cell::new(None),
        asked: Cell::default(),
        resizes: Cell::new(0),
        sheet: RefCell::default(),
        username: RefCell::default(),
    });
    session.view.set_session(&session);
    OPEN.with_borrow_mut(|open| open.insert(id, session.clone()));
    session.window.makeKeyAndOrderFront(None);
    session.window.makeFirstResponder(Some(&session.view));
    session.connect();
}

impl Session {
    pub fn is_connected(&self) -> bool {
        self.connected.get()
    }

    /// Passes on what the user does, if there's a desktop to do it on.
    pub fn input(&self, msg: &ToSession) {
        if self.connected.get() {
            self.send(msg);
        }
    }

    fn send(&self, msg: &ToSession) {
        if let Some(connection) = &*self.connection.borrow() {
            connection.send(msg);
        }
    }

    fn connect(&self) {
        let attempt = self.attempt.get() + 1;
        self.attempt.set(attempt);
        self.connected.set(false);
        self.was_connected.set(false);
        self.cancelled.set(false);
        self.picture.take();
        self.status.busy(&format!("Connecting to {}…", self.host));

        let (width, height, scale) = self.wanted_size();
        self.asked.set((width, height, scale));
        let args = vec![
            format!("/v:{}", self.host),
            format!("/size:{width}x{height}"),
            format!("/scale-desktop:{scale}"),
            "+dynamic-resolution".into(),
            "-clipboard".into(),
            "/sound".into(),
            "/gfx".into(),
            "/network:auto".into(),
        ];
        let id = self.id;
        let started = Connection::start(args, &connection::log_path(&self.host), move |msg| {
            if let Some(session) = find(id).filter(|s| s.attempt.get() == attempt) {
                session.on_message(msg);
            }
        });
        match started {
            Ok(connection) => *self.connection.borrow_mut() = Some(connection),
            Err(e) => self.ended(Some(Ending {
                title: "Couldn’t Start the Session",
                message: format!("macOS said: {e}."),
            })),
        }
    }

    fn on_message(&self, msg: Option<FromSession>) {
        let mtm = self.window.mtm();
        let id = self.id;
        match msg {
            Some(FromSession::Surface {
                name,
                width,
                height,
                stride,
            }) => {
                let pid = self.connection.borrow().as_ref().map_or(0, |c| c.pid);
                match Reader::open(pid, &name, width, height, stride) {
                    Ok(picture) => *self.picture.borrow_mut() = Some(picture),
                    Err(e) => eprintln!("plainrdp: {e}"),
                }
            }
            Some(FromSession::Dirty) => self.draw(),
            Some(FromSession::Connected) => {
                self.connected.set(true);
                self.was_connected.set(true);
                self.status.hide();
                self.view.sync_locks();
                // The window may have changed meanwhile.
                self.resized();
            }
            Some(FromSession::Reconnecting) => {
                self.connected.set(false);
                self.status.busy(&format!("Connecting to {} again…", self.host));
            }
            Some(FromSession::Pointer(pointer)) => self.view.set_pointer(match pointer {
                Pointer::Arrow => None,
                Pointer::Hidden => Some((1, 1, 0, 0, vec![0; 4])),
                Pointer::Image {
                    width,
                    height,
                    x,
                    y,
                    data,
                } => {
                    let sides = 1..=MAX_POINTER;
                    let sane = sides.contains(&width) && sides.contains(&height);
                    let pixels = BASE64.decode(data).unwrap_or_default();
                    (sane && pixels.len() == (width * height * 4) as usize).then_some((width, height, x, y, pixels))
                }
            }),
            Some(FromSession::Cert(cert)) => {
                let sheet = prompts::certificate(mtm, &self.window, &cert, move |accept| {
                    if let Some(session) = find(id) {
                        session.sheet.take();
                        session.cancelled.set(accept == 0);
                        session.send(&ToSession::CertReply { accept });
                    }
                });
                *self.sheet.borrow_mut() = Some(sheet);
            }
            Some(FromSession::Auth { username, .. }) => {
                let username = if username.is_empty() {
                    self.username.borrow().clone()
                } else {
                    username
                };
                let sheet = prompts::sign_in(mtm, &self.window, &self.host, &username, move |answer| {
                    if let Some(session) = find(id) {
                        session.sheet.take();
                        session.sign_in(answer);
                    }
                });
                *self.sheet.borrow_mut() = Some(sheet);
            }
            Some(FromSession::Ended { error, info }) => {
                let ending = ending::classify(&error, &info, self.was_connected.get(), &self.host);
                self.ended(ending.filter(|_| !self.cancelled.get()));
            }
            Some(FromSession::BadArgs) => self.ended(Some(Ending {
                title: "Couldn’t Connect",
                message: format!("“{}” isn’t a name or address that PlainRDP can use.", self.host),
            })),
            None => self.ended(Some(Ending {
                title: "The Session Crashed",
                message: "Other sessions aren’t affected. Your apps on the computer may still be running.".into(),
            })),
        }
    }

    fn sign_in(&self, answer: Option<(String, String)>) {
        self.cancelled.set(answer.is_none());
        let reply = match answer {
            Some((name, password)) => {
                *self.username.borrow_mut() = name.clone();
                let (domain, username) = match name.split_once('\\') {
                    Some((domain, name)) => (domain.to_string(), name.to_string()),
                    None => (String::new(), name),
                };
                ToSession::AuthReply {
                    ok: true,
                    username,
                    password,
                    domain,
                }
            }
            None => ToSession::AuthReply {
                ok: false,
                username: String::new(),
                password: String::new(),
                domain: String::new(),
            },
        };
        self.send(&reply);
    }

    /// The session is over. With nothing to say, its window goes too.
    fn ended(&self, ending: Option<Ending>) {
        self.view.release_all();
        self.connected.set(false);
        self.connection.take();
        self.view.set_pointer(None);
        let sheet = self.sheet.take();
        if let Some(sheet) = sheet {
            self.window.endSheet(&sheet);
        }
        match ending {
            Some(ending) => self.status.message(ending.title, &ending.message),
            None => self.window.close(),
        }
    }

    // -- Picture and size ------------------------------------------------------

    fn draw(&self) {
        let wait = self.drawn.get().and_then(|at| FRAME_TIME.checked_sub(at.elapsed()));
        if let Some(wait) = wait {
            let (id, attempt) = (self.id, self.attempt.get());
            later(wait, move || {
                if let Some(session) = find(id).filter(|s| s.attempt.get() == attempt) {
                    session.draw();
                }
            });
            return;
        }
        // Before copying it, so that a later change is drawn again.
        if let Some(connection) = &*self.connection.borrow() {
            connection.dirty.store(false, Ordering::Release);
        }
        if let Some(picture) = &*self.picture.borrow() {
            self.view.show(picture);
        }
        self.drawn.set(Some(Instant::now()));
    }

    /// The view's size in pixels, and the display's scale in percent.
    fn wanted_size(&self) -> (u32, u32, u32) {
        let size = self.view.convertSizeToBacking(self.view.bounds().size);
        let side = |v: f64| (v.round() as u32).clamp(MIN_SIDE, MAX_SIDE);
        let scale = (self.window.backingScaleFactor() * 100.0).round() as u32;
        (side(size.width) & !1, side(size.height), scale.clamp(100, 500))
    }

    /// Asks for a desktop that fits, once the window has settled.
    pub fn resized(&self) {
        let count = self.resizes.get().wrapping_add(1);
        self.resizes.set(count);
        let id = self.id;
        later(RESIZE_DELAY, move || {
            let Some(session) = find(id).filter(|s| s.resizes.get() == count && s.connected.get()) else {
                return;
            };
            let wanted = session.wanted_size();
            if session.asked.replace(wanted) != wanted {
                let (width, height, scale) = wanted;
                session.send(&ToSession::Resize { width, height, scale });
            }
        });
    }
}

/// Runs something on the main thread after a while.
fn later(wait: Duration, run: impl FnOnce() + Send + 'static) {
    let when = DispatchTime::try_from(wait).unwrap_or(DispatchTime::NOW);
    let _ = DispatchQueue::main().after(when, run);
}

/// What's shown in the middle of the window while there's no desktop.
struct Status {
    stack: Retained<NSStackView>,
    title: Retained<NSTextField>,
    message: Retained<NSTextField>,
    buttons: Retained<NSStackView>,
}

impl Status {
    fn new(mtm: MainThreadMarker, target: &Delegate, content: &NSView) -> Self {
        let white = NSColor::whiteColor();
        let title = NSTextField::labelWithString(ns_string!(""), mtm);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(20.0)));
        title.setTextColor(Some(&white));
        let message = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
        message.setTextColor(Some(&white.colorWithAlphaComponent(0.75)));
        message.setAlignment(NSTextAlignment::Center);
        message.setPreferredMaxLayoutWidth(400.0);
        let button = |title: &NSString, action| unsafe {
            NSButton::buttonWithTitle_target_action(title, Some(target), Some(action), mtm)
        };
        let log = button(ns_string!("Show Log"), sel!(showLog:));
        let again = button(ns_string!("Reconnect"), sel!(reconnect:));
        again.setKeyEquivalent(ns_string!("\r"));
        let buttons = NSStackView::stackViewWithViews(&NSArray::from_slice(&[&**log as &NSView, &**again]), mtm);
        buttons.setSpacing(8.0);

        let views: [&NSView; 3] = [&title, &message, &buttons];
        let stack = NSStackView::stackViewWithViews(&NSArray::from_slice(&views), mtm);
        stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        stack.setAlignment(NSLayoutAttribute::CenterX);
        stack.setSpacing(12.0);
        stack.setTranslatesAutoresizingMaskIntoConstraints(false);
        content.addSubview(&stack);
        stack
            .centerXAnchor()
            .constraintEqualToAnchor(&content.centerXAnchor())
            .setActive(true);
        stack
            .centerYAnchor()
            .constraintEqualToAnchor(&content.centerYAnchor())
            .setActive(true);
        Self {
            stack,
            title,
            message,
            buttons,
        }
    }

    fn set(&self, title: &str, message: &str, buttons: bool) {
        self.title.setStringValue(&NSString::from_str(title));
        self.message.setStringValue(&NSString::from_str(message));
        self.message.setHidden(message.is_empty());
        self.buttons.setHidden(!buttons);
        self.stack.setHidden(false);
    }

    fn busy(&self, title: &str) {
        self.set(title, "", false);
    }

    fn message(&self, title: &str, message: &str) {
        self.set(title, message, true);
    }

    fn hide(&self) {
        self.stack.setHidden(true);
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPSessionDelegate"]
    #[ivars = u32]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _: &NSNotification) {
            let session = OPEN.with_borrow_mut(|open| open.remove(self.ivars()));
            if let Some(session) = session {
                session.connection.take();
                // AppKit is still using the window and this delegate.
                let kept = MainThreadOnlyBox(session);
                DispatchQueue::main().exec_async(move || drop(kept));
            }
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _: &NSNotification) {
            if let Some(session) = find(*self.ivars()) {
                session.view.sync_locks();
            }
        }

        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _: &NSNotification) {
            if let Some(session) = find(*self.ivars()) {
                session.view.release_all();
            }
        }

        /// It's on another display.
        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn did_change_backing_properties(&self, _: &NSNotification) {
            if let Some(session) = find(*self.ivars()) {
                session.resized();
            }
        }
    }

    impl Delegate {
        #[unsafe(method(reconnect:))]
        fn reconnect(&self, _: Option<&AnyObject>) {
            if let Some(session) = find(*self.ivars()) {
                session.window.makeFirstResponder(Some(&session.view));
                session.connect();
            }
        }

        #[unsafe(method(showLog:))]
        fn show_log(&self, _: Option<&AnyObject>) {
            if let Some(session) = find(*self.ivars()) {
                let path = connection::log_path(&session.host);
                let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, id: u32) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(id);
        unsafe { msg_send![super(this), init] }
    }
}

/// Something made on the main thread that comes back to it.
struct MainThreadOnlyBox(#[allow(dead_code)] Rc<Session>);

// SAFETY: it's only made and dropped on the main thread.
unsafe impl Send for MainThreadOnlyBox {}
