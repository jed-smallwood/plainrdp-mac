//! A session's window: the desktop, or what's going on while there isn't one.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSButton, NSColor, NSEvent, NSEventModifierFlags, NSFont,
    NSLayoutAttribute, NSStackView, NSTextAlignment, NSTextField, NSUserInterfaceLayoutOrientation, NSView, NSWindow,
    NSWindowDelegate, NSWindowOcclusionState, NSWindowOrderingMode, NSWindowStyleMask, NSWindowTabbingMode,
    NSWorkspace,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSArray, NSNotification, NSObject, NSSize, NSString, NSURL, ns_string};

use super::clipboard::Clipboard;
use super::connection::{self, Connection};
use super::notice::Notice;
use super::view::DesktopView;
use super::{MainOnly, avatar, keychain, keys, later, library, new_window, on_main, prompts, proton, ui};
use crate::args;
use crate::ending::{self, Ending};
use crate::frame::Reader;
use crate::ipc::{FromSession, Pointer, ToSession};
use crate::managers::{self, Manager};
use crate::profile::{self, DesktopLogin, Profile, ScreenMode};
use crate::sshkeys::Link;

/// How long the window has to keep its size before the desktop follows.
const RESIZE_DELAY: Duration = Duration::from_millis(300);
/// The least time between two pictures.
const FRAME_TIME: Duration = Duration::from_millis(8);
/// The same, for one that's only in the Overview.
const HIDDEN_FRAME_TIME: Duration = Duration::from_millis(400);
/// GNOME asks for the password on a second screen.
const LOGIN_PAUSE: Duration = Duration::from_millis(1500);
const MIN_SIDE: u32 = 200;
const MAX_SIDE: u32 = 8192;
const MAX_POINTER: u32 = 384;

thread_local! {
    /// The open windows, by number. Only on the main thread.
    static OPEN: RefCell<HashMap<u32, Rc<Session>>> = RefCell::default();
    static LAST: Cell<u32> = const { Cell::new(0) };
}

pub fn find(id: u32) -> Option<Rc<Session>> {
    OPEN.with_borrow(|open| open.get(&id).cloned())
}

pub fn all() -> Vec<Rc<Session>> {
    OPEN.with_borrow(|open| open.values().cloned().collect())
}

/// The session of a connection (see `Profile::key`).
pub fn of(key: &str) -> Option<Rc<Session>> {
    all().into_iter().find(|s| s.profile.borrow().key() == key)
}

pub fn in_front(mtm: MainThreadMarker) -> Option<Rc<Session>> {
    let key = NSApplication::sharedApplication(mtm).keyWindow()?;
    all().into_iter().find(|s| s.window == key)
}

/// A connection was changed, or saved for the first time. Its session takes the
/// new name; the rest applies when it connects again.
pub fn saved(old_key: &str, p: &Profile) {
    if let Some(session) = of(old_key) {
        *session.profile.borrow_mut() = p.clone();
        session.show_name();
    }
}

/// Opens a connection's log. False if there's none.
pub fn show_log(name: &str) -> bool {
    let path = connection::log_path(name);
    path.exists() && {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        NSWorkspace::sharedWorkspace().openURL(&url)
    }
}

/// How a session is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Connecting,
    Connected,
    /// And why, in a few words.
    Ended(String),
}

/// A password that was typed, to keep once it has proved right.
struct Typed {
    account: Profile,
    password: String,
    remember: bool,
}

pub struct Session {
    pub id: u32,
    profile: RefCell<Profile>,
    window: Retained<NSWindow>,
    view: Retained<DesktopView>,
    status: Status,
    /// The window doesn't keep its delegate.
    _delegate: Retained<Delegate>,
    connection: RefCell<Option<Connection>>,
    /// Counts connections, to tell messages of an earlier one.
    attempt: Cell<u32>,
    state: RefCell<State>,
    was_connected: Cell<bool>,
    /// The user refused the certificate or cancelled signing in, and knows why it
    /// ended.
    cancelled: Cell<bool>,
    /// A saved password was refused, so the user has to type one.
    refused: Cell<bool>,
    typed: RefCell<Option<Typed>>,
    cant_type: Cell<bool>,
    pub clipboard: Clipboard,
    pub notices: Notice,
    /// SSH keys being shared with the computer.
    keys: RefCell<Option<Link>>,
    picture: RefCell<Option<Reader>>,
    drawn: Cell<Option<Instant>>,
    drawing: Cell<bool>,
    /// The size last asked for, with the scale.
    asked: Cell<(u32, u32, u32)>,
    resizes: Cell<u32>,
    sheet: RefCell<Option<Retained<NSWindow>>>,
}

/// Shows a connection's session, or opens a window and connects.
pub fn open(mtm: MainThreadMarker, p: &Profile) {
    if let Some(session) = of(&p.key()) {
        session.show();
        if matches!(session.state(), State::Ended(_)) {
            session.connect();
        }
        return;
    }
    let id = LAST.get() + 1;
    LAST.set(id);
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let window = new_window(mtm, NSSize::new(1280.0, 800.0), style);
    window.setTabbingIdentifier(ns_string!("sessions"));
    window.setTabbingMode(if p.opens_in_tab() {
        NSWindowTabbingMode::Preferred
    } else {
        NSWindowTabbingMode::Disallowed
    });
    window.setRestorable(false);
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
        profile: RefCell::new(p.clone()),
        window,
        view,
        status,
        _delegate: delegate,
        connection: RefCell::default(),
        attempt: Cell::new(0),
        state: RefCell::new(State::Connecting),
        was_connected: Cell::new(false),
        cancelled: Cell::new(false),
        refused: Cell::new(false),
        typed: RefCell::default(),
        cant_type: Cell::new(false),
        clipboard: Clipboard::default(),
        notices: Notice::default(),
        keys: RefCell::default(),
        picture: RefCell::default(),
        drawn: Cell::new(None),
        drawing: Cell::new(false),
        asked: Cell::default(),
        resizes: Cell::new(0),
        sheet: RefCell::default(),
    });
    session.view.set_session(&session);
    let neighbour = all()
        .into_iter()
        .filter(|s| p.opens_in_tab() && s.profile.borrow().opens_in_tab() && !s.window.isMiniaturized())
        .max_by_key(|s| s.id);
    OPEN.with_borrow_mut(|open| open.insert(id, session.clone()));
    session.show_name();
    if let Some(neighbour) = neighbour {
        neighbour
            .window
            .addTabbedWindow_ordered(&session.window, NSWindowOrderingMode::Above);
    }
    session.show();
    if p.screen != ScreenMode::Window {
        session.window.toggleFullScreen(None);
    }
    session.connect();
}

impl Session {
    pub fn is_connected(&self) -> bool {
        *self.state.borrow() == State::Connected
    }

    /// Whether what the user does goes to this session.
    pub fn is_in_front(&self) -> bool {
        self.window.isKeyWindow()
    }

    pub fn window(&self) -> &NSWindow {
        &self.window
    }

    /// A question on the window, which goes with the session.
    pub fn set_sheet(&self, sheet: Option<Retained<NSWindow>>) {
        *self.sheet.borrow_mut() = sheet;
    }

    /// Says something over the desktop for a while.
    pub fn notice(&self, text: &str, details: Option<String>) {
        self.notices.show(self.id, &self.window, text, details);
    }

    pub fn shares_keys(&self) -> bool {
        self.keys.borrow().is_some()
    }

    pub fn share_keys(&self) {
        let link = keys::share(self);
        *self.keys.borrow_mut() = link;
    }

    pub fn stop_sharing_keys(&self) {
        self.keys.take();
    }

    pub fn shares_clipboard(&self) -> bool {
        self.profile.borrow().clipboard
    }

    pub fn state(&self) -> State {
        self.state.borrow().clone()
    }

    fn set_state(&self, state: State) {
        if self.state.replace(state.clone()) != state {
            library::sessions_changed();
        }
    }

    pub fn profile(&self) -> Profile {
        self.profile.borrow().clone()
    }

    pub fn name(&self) -> String {
        self.profile.borrow().name.clone()
    }

    pub fn image(&self) -> Option<CFRetained<CGImage>> {
        self.view.image()
    }

    pub fn show(&self) {
        self.window.makeKeyAndOrderFront(None);
        self.window.makeFirstResponder(Some(&self.view));
    }

    pub fn close(&self) {
        self.window.close();
    }

    fn show_name(&self) {
        let p = self.profile.borrow();
        self.window.setTitle(&NSString::from_str(&p.name));
        let face = ui::image_view(self.window.mtm(), &avatar::of(&p, 16.0), 16.0);
        self.window.tab().setAccessoryView(Some(&face));
        library::sessions_changed();
    }

    /// Passes on what the user does, if there's a desktop to do it on.
    pub fn input(&self, msg: &ToSession) {
        if self.is_connected() {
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
        self.set_state(State::Connecting);
        self.was_connected.set(false);
        self.cancelled.set(false);
        self.typed.take();
        self.picture.take();
        let p = self.profile();
        self.status.busy(&format!("Connecting to {}…", p.name));

        let (width, height, scale) = self.wanted_size();
        self.asked.set((width, height, scale));
        let args = match args::build(&p, (width, height, scale)) {
            Ok(args) => args,
            Err(message) => {
                return self.ended(Some(Ending {
                    title: "Couldn’t Connect",
                    message,
                }));
            }
        };
        let id = self.id;
        let started = Connection::start(args, &connection::log_path(&p.name), move |msg| {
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
                self.set_state(State::Connected);
                self.was_connected.set(true);
                self.refused.set(false);
                self.keep_typed();
                self.status.hide();
                self.view.sync_locks();
                self.clipboard.connected(self);
                // It goes on when the desktop connects again.
                if !self.shares_keys() {
                    self.share_keys();
                }
                // The window may have changed meanwhile.
                self.resized();
            }
            Some(FromSession::Reconnecting) => {
                self.set_state(State::Connecting);
                self.status.busy(&format!("Connecting to {} again…", self.name()));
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
            Some(FromSession::Auth { username, domain }) => self.on_auth(username, domain),
            Some(FromSession::Copied { clip, data }) => self.clipboard.copied(self, clip, data),
            Some(FromSession::TookFiles { count }) => self.clipboard.took_files(count),
            Some(FromSession::WantPaste { id: paste, clip }) => {
                if let Some(session) = find(id) {
                    self.clipboard.wanted(&session, paste, clip);
                }
            }
            Some(FromSession::CantType) => {
                self.cant_type.set(true);
                self.tell(
                    "Couldn’t Type the Desktop Login",
                    "The computer’s keyboard layout has no keys for some of its characters. Nothing was typed.",
                );
            }
            Some(FromSession::Ended { error, info }) => {
                if ending::is_refusal(&error) {
                    self.refused.set(true);
                }
                let ending = ending::classify(&error, &info, self.was_connected.get(), &self.name());
                self.ended(ending.filter(|_| !self.cancelled.get()));
            }
            Some(FromSession::BadArgs) => self.ended(Some(Ending {
                title: "Couldn’t Connect",
                message: format!(
                    "“{}” isn’t a name or address that PlainRDP can use.",
                    self.profile.borrow().host
                ),
            })),
            None => self.ended(Some(Ending {
                title: "The Session Crashed",
                message: "Other sessions aren’t affected. Your apps on the computer may still be running.".into(),
            })),
        }
    }

    fn tell(&self, title: &str, message: &str) {
        ui::tell(self.window.mtm(), Some(&self.window), title, message);
    }

    /// The computer wants a user name and password.
    fn on_auth(&self, username: String, domain: String) {
        let mut p = self.profile();
        if !p.password_ref.is_empty() {
            return self.ask_manager(p.password_ref);
        }
        if !username.is_empty() {
            (p.username, p.domain) = (username, domain);
        }
        if self.refused.get() {
            return self.ask(&p);
        }
        // macOS may ask the user first, and the app mustn't freeze meanwhile.
        let (id, attempt) = (self.id, self.attempt.get());
        std::thread::spawn(move || {
            let saved = keychain::password(&p);
            on_main(move || {
                let session = find(id).filter(|s| s.attempt.get() == attempt && s.state() == State::Connecting);
                let Some(session) = session else { return };
                match saved {
                    Some(password) => session.reply(&p, password),
                    None => session.ask(&p),
                }
            });
        });
    }

    fn reply(&self, account: &Profile, password: String) {
        self.send(&ToSession::AuthReply {
            ok: true,
            username: account.username.clone(),
            password,
            domain: account.domain.clone(),
        });
    }

    fn cancel_sign_in(&self) {
        self.cancelled.set(true);
        self.send(&ToSession::AuthReply {
            ok: false,
            username: String::new(),
            password: String::new(),
            domain: String::new(),
        });
    }

    fn ask(&self, p: &Profile) {
        let (id, p) = (self.id, p.clone());
        let user = p.display_user();
        let refused = self.refused.get();
        let sheet = prompts::sign_in(
            self.window.mtm(),
            &self.window,
            &self.name(),
            &user,
            refused,
            move |answer| {
                let Some(session) = find(id) else { return };
                session.sheet.take();
                let Some(answer) = answer else {
                    return session.cancel_sign_in();
                };
                let mut account = p.clone();
                account.set_user(&answer.username);
                *session.typed.borrow_mut() = Some(Typed {
                    account: account.clone(),
                    password: answer.password.clone(),
                    remember: answer.remember,
                });
                session.reply(&account, answer.password);
            },
        );
        *self.sheet.borrow_mut() = Some(sheet);
    }

    /// It worked: keep the password if the user wants that, and the user name of
    /// a saved connection.
    fn keep_typed(&self) {
        let Some(typed) = self.typed.take() else { return };
        if typed.remember
            && let Err(e) = keychain::set_password(&typed.account, &typed.password)
        {
            self.tell("The Password Wasn’t Saved", &format!("The keychain said: {e}"));
        }
        let mut p = self.profile();
        if p.same_account(&typed.account) {
            return;
        }
        (p.username, p.domain) = (typed.account.username, typed.account.domain);
        if p.path.is_some()
            && let Err(e) = profile::save(&mut p)
        {
            eprintln!("plainrdp: couldn't save the user name: {e}");
        }
        *self.profile.borrow_mut() = p;
        library::connections_changed();
    }

    /// Gets the sign-in from a password manager, which may wait for the user to
    /// unlock it.
    fn ask_manager(&self, reference: String) {
        let manager = Manager::of(&reference).map_or("the password manager", Manager::name);
        self.status.busy(&format!("Asking {manager} for the password…"));
        let (id, attempt) = (self.id, self.attempt.get());
        std::thread::spawn(move || {
            let found = managers::read_login(&reference);
            on_main(move || {
                let session = find(id).filter(|s| s.attempt.get() == attempt && s.state() == State::Connecting);
                let Some(session) = session else { return };
                match found {
                    Ok((user, password)) => {
                        let mut p = session.profile();
                        if let Some(user) = user {
                            let domain = std::mem::take(&mut p.domain);
                            p.set_user(&user);
                            if p.domain.is_empty() {
                                p.domain = domain;
                            }
                        }
                        session.status.busy(&format!("Connecting to {}…", p.name));
                        session.reply(&p, password);
                    }
                    Err(e) if managers::needs_proton_sign_in(&e) => {
                        proton::sign_in(&session.window, move |ok| {
                            let session = find(id).filter(|s| s.attempt.get() == attempt);
                            match session {
                                Some(session) if ok => session.ask_manager(reference.clone()),
                                Some(session) => session.cancel_sign_in(),
                                None => {}
                            }
                        });
                    }
                    Err(message) => {
                        session.cancel_sign_in();
                        session.ended(Some(Ending {
                            title: "Couldn’t Get the Password",
                            message,
                        }));
                    }
                }
            });
        });
    }

    // -- Desktop login ---------------------------------------------------------

    pub fn has_desktop_login(&self) -> bool {
        self.profile.borrow().desktop_login != DesktopLogin::None
    }

    /// Types the connection's desktop login into a login screen in the session.
    pub fn type_desktop_login(&self) {
        if !self.is_connected() {
            return;
        }
        let (id, attempt, p) = (self.id, self.attempt.get(), self.profile());
        std::thread::spawn(move || {
            let found = keychain::desktop_login(&p);
            on_main(move || {
                let Some(session) = find(id).filter(|s| s.attempt.get() == attempt && s.is_connected()) else {
                    return;
                };
                match found {
                    Ok(login) => session.type_when_released(login, 0),
                    Err(e) if managers::needs_proton_sign_in(&e) => {
                        proton::sign_in(&session.window, move |ok| {
                            if let Some(session) = find(id).filter(|_| ok) {
                                session.type_desktop_login();
                            }
                        });
                    }
                    Err(e) => session.tell("Couldn’t Type the Desktop Login", &e),
                }
            });
        });
    }

    /// Waits up to 3 seconds for the shortcut's keys to be let go, which would
    /// change what's typed.
    fn type_when_released(&self, (user, password): (Option<String>, String), waited: u32) {
        let (id, attempt) = (self.id, self.attempt.get());
        let modifiers = NSEventModifierFlags::Shift
            | NSEventModifierFlags::Control
            | NSEventModifierFlags::Option
            | NSEventModifierFlags::Command;
        if NSEvent::modifierFlags_class().intersects(modifiers) && waited < 60 {
            later(Duration::from_millis(50), move || {
                if let Some(session) = find(id).filter(|s| s.attempt.get() == attempt) {
                    session.type_when_released((user, password), waited + 1);
                }
            });
            return;
        }
        self.view.release_all();
        self.cant_type.set(false);
        let typing = |text: String, also: String| ToSession::Type {
            text,
            enter: true,
            also,
        };
        let Some(user) = user else {
            return self.input(&typing(password, String::new()));
        };
        self.input(&typing(user, password.clone()));
        later(LOGIN_PAUSE, move || {
            let session = find(id).filter(|s| s.attempt.get() == attempt && !s.cant_type.get());
            if let Some(session) = session {
                session.input(&typing(password, String::new()));
            }
        });
    }

    /// The session is over. With nothing to say, its window goes too.
    fn ended(&self, ending: Option<Ending>) {
        self.view.release_all();
        if self.connection.take().is_none() && matches!(self.state(), State::Ended(_)) {
            return;
        }
        self.clipboard.ended();
        self.stop_sharing_keys();
        self.notices.hide();
        let title = ending.as_ref().map_or("Disconnected", |e| e.title);
        self.set_state(State::Ended(title.to_string()));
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
        if self.drawing.get() {
            return;
        }
        let seen = self.window.occlusionState().contains(NSWindowOcclusionState::Visible);
        let time = if seen { FRAME_TIME } else { HIDDEN_FRAME_TIME };
        let wait = self.drawn.get().and_then(|at| time.checked_sub(at.elapsed()));
        if let Some(wait) = wait {
            self.drawing.set(true);
            let id = self.id;
            later(wait, move || {
                if let Some(session) = find(id) {
                    session.drawing.set(false);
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
            let Some(session) = find(id).filter(|s| s.resizes.get() == count && s.is_connected()) else {
                return;
            };
            if !args::follows_window(&session.profile.borrow()) {
                return;
            }
            let wanted = session.wanted_size();
            if session.asked.replace(wanted) != wanted {
                let (width, height, scale) = wanted;
                session.send(&ToSession::Resize { width, height, scale });
            }
        });
    }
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
                library::sessions_changed();
                // AppKit is still using the window and this delegate.
                let kept = MainOnly::new(session);
                on_main(move || drop(kept.take()));
            }
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _: &NSNotification) {
            if let Some(session) = find(*self.ivars()) {
                session.view.sync_locks();
                session.clipboard.arrived(&session);
            }
        }

        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _: &NSNotification) {
            if let Some(session) = find(*self.ivars()) {
                session.view.release_all();
                session.clipboard.left();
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
                show_log(&session.name());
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
