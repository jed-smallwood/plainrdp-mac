//! A session: its desktop, or what's going on while there isn't one. It's in a tab
//! of the main window, or in a window of its own.

mod spread;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSEvent, NSEventModifierFlags, NSView, NSWindow, NSWindowDelegate, NSWindowOcclusionState, NSWindowStyleMask,
    NSWindowTabbingMode, NSWorkspace,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSNotification, NSObject, NSPoint, NSRect, NSSize, NSString, NSURL};

use super::clipboard::Clipboard;
use super::connection::{self, Connection};
use super::notice::Notice;
use super::page::{Choice, Page};
use super::view::{self, DesktopView};
use super::{MainOnly, avatar, keychain, keys, later, library, new_window, on_main, prompts, proton, ui};
use crate::args;
use crate::displays;
use crate::ending::{self, Ending};
use crate::frame::Reader;
use crate::ipc::{Display, FromSession, Pointer, ToSession};
use crate::managers::{self, Manager};
use crate::profile::{self, DesktopLogin, Profile, ScreenMode};
use crate::sshkeys::Link;

pub use spread::screens_changed;

/// How long the window has to keep its size before the desktop follows.
const RESIZE_DELAY: Duration = Duration::from_millis(300);
/// The least time between two pictures.
const FRAME_TIME: Duration = Duration::from_millis(8);
/// The same, for one that's only in the Overview.
const HIDDEN_FRAME_TIME: Duration = Duration::from_millis(400);
/// GNOME asks for the password on a second screen.
const LOGIN_PAUSE: Duration = Duration::from_millis(1500);
const MAX_POINTER: u32 = 384;

thread_local! {
    /// The open windows, by number. Only on the main thread.
    static OPEN: RefCell<HashMap<u32, Rc<Session>>> = RefCell::default();
    static LAST: Cell<u32> = const { Cell::new(0) };
    /// The session that what the user does goes to.
    static FRONT: Cell<Option<u32>> = const { Cell::new(None) };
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

pub fn in_front() -> Option<Rc<Session>> {
    all().into_iter().find(|s| s.is_in_front())
}

/// Another window or tab may have come to the front.
pub fn front_changed() {
    set_front(in_front());
}

/// The window in front no longer is.
pub fn front_left() {
    set_front(None);
}

fn set_front(session: Option<Rc<Session>>) {
    let new = session.as_ref().map(|s| s.id);
    let old = FRONT.replace(new);
    if old == new {
        return;
    }
    if let Some(old) = old.and_then(find) {
        old.view.release_all();
        old.clipboard.left();
    }
    if let Some(session) = session {
        session.view.sync_locks();
        session.clipboard.arrived(&session);
    }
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

/// A session's own window, when it isn't in a tab.
struct Own {
    window: Retained<NSWindow>,
    /// The window doesn't keep it.
    _delegate: Retained<Delegate>,
    /// Closing it puts the session back in a tab.
    returns: bool,
    /// The place it had among the tabs.
    place: usize,
    /// Leaving full screen does so too.
    only_full_screen: bool,
}

pub struct Session {
    pub id: u32,
    profile: RefCell<Profile>,
    /// What moves between tabs and windows: the desktop, and the page over it.
    pane: Retained<NSView>,
    view: Retained<DesktopView>,
    page: Page,
    own: RefCell<Option<Own>>,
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
    /// All of the desktop as last drawn, for the Overview.
    image: RefCell<Option<CFRetained<CGImage>>>,
    drawn: Cell<Option<Instant>>,
    drawing: Cell<bool>,
    /// The displays last asked for, and the Mac's numbers of them.
    asked: RefCell<Vec<(Display, u32)>>,
    resizes: Cell<u32>,
    sheet: RefCell<Option<Retained<NSWindow>>>,
    // For being on all displays: see `spread.rs`.
    everywhere: Cell<bool>,
    others: RefCell<Vec<spread::Other>>,
    /// Its own window is on its way into full screen, or out of it.
    moving: Cell<bool>,
    /// Its own window is in full screen.
    full: Cell<bool>,
    /// It's to leave full screen when it can.
    leaving: Cell<bool>,
    /// Windows were added since it last got the keyboard.
    added: Cell<bool>,
    /// Counts changes to full screen.
    moves: Cell<u32>,
    /// Displays that macOS wouldn't show it on.
    skipped: RefCell<Vec<u32>>,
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
    let pane = NSView::new(mtm);
    let view = DesktopView::new(mtm, pane.bounds());
    ui::fill(&pane, &view, (0.0, 0.0));
    let page = Page::new(mtm);
    ui::fill(&pane, page.view(), (0.0, 0.0));

    let session = Rc::new(Session {
        id,
        profile: RefCell::new(p.clone()),
        pane,
        view,
        page,
        own: RefCell::default(),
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
        image: RefCell::default(),
        drawn: Cell::new(None),
        drawing: Cell::new(false),
        asked: RefCell::default(),
        resizes: Cell::new(0),
        sheet: RefCell::default(),
        everywhere: Cell::new(false),
        others: RefCell::default(),
        moving: Cell::new(false),
        full: Cell::new(false),
        leaving: Cell::new(false),
        added: Cell::new(false),
        moves: Cell::new(0),
        skipped: RefCell::default(),
    });
    session.view.set_session(&session);
    OPEN.with_borrow_mut(|open| open.insert(id, session.clone()));
    if p.opens_in_tab() {
        library::get(mtm).add_tab(&session, usize::MAX);
        session.show();
    } else {
        let full = p.screen != ScreenMode::Window;
        if p.screen == ScreenMode::AllMonitors {
            session.start_everywhere();
        }
        session.move_to_window(None, full, !p.separate_window);
    }
    session.connect();
}

impl Session {
    pub fn is_connected(&self) -> bool {
        *self.state.borrow() == State::Connected
    }

    /// Whether what the user does goes to this session.
    pub fn is_in_front(&self) -> bool {
        self.is_shown() && (self.window().isKeyWindow() || self.other_windows().iter().any(|w| w.isKeyWindow()))
    }

    /// Whether its tab is the one chosen, or it has a window of its own.
    pub fn is_shown(&self) -> bool {
        self.own.borrow().is_some() || library::shows(self.id)
    }

    pub fn is_in_tab(&self) -> bool {
        self.own.borrow().is_none()
    }

    /// The window it's in.
    pub fn window(&self) -> Retained<NSWindow> {
        match &*self.own.borrow() {
            Some(own) => own.window.clone(),
            None => library::get(self.pane.mtm()).window.clone(),
        }
    }

    pub fn pane(&self) -> &NSView {
        &self.pane
    }

    /// Chooses its tab, for a question on it.
    fn reveal(&self) {
        if self.is_in_tab() {
            library::choose_tab(self.id);
        }
    }

    /// Gives the desktop the keyboard.
    pub fn focus(&self) {
        self.window().makeFirstResponder(Some(&self.view));
    }

    /// Its tab was chosen: what waited meanwhile can go on.
    pub fn came_up(&self) {
        self.focus();
        self.resized();
        self.draw();
    }

    fn end_sheet(&self) {
        let sheet = self.sheet.take();
        if let Some(sheet) = sheet
            && let Some(parent) = sheet.sheetParent()
        {
            parent.endSheet(&sheet);
        }
    }

    // -- Its own window --------------------------------------------------------

    /// Moves it to a window of its own, with the window's top at a point.
    /// `returns` is whether it belongs in a tab.
    pub fn move_to_window(&self, at: Option<NSPoint>, full_screen: bool, returns: bool) {
        if self.own.borrow().is_some() {
            return;
        }
        let mtm = self.pane.mtm();
        let size = self.pane.bounds().size;
        let size = if size.width < 480.0 || size.height < 320.0 {
            NSSize::new(1280.0, 800.0)
        } else {
            size
        };
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        let window = new_window(mtm, size, style);
        window.setRestorable(false);
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        window.setContentMinSize(NSSize::new(480.0, 320.0));
        window.setTitle(&NSString::from_str(&self.name()));
        match at {
            Some(at) => window.setFrameTopLeftPoint(NSPoint::new(at.x - 90.0, at.y + 14.0)),
            None => window.center(),
        }
        let delegate = Delegate::new(mtm, self.id, None);
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        *self.own.borrow_mut() = Some(Own {
            window: window.clone(),
            _delegate: delegate,
            returns,
            place: usize::MAX,
            only_full_screen: full_screen && returns,
        });
        let place = library::get(mtm).remove_tab(self.id);
        if let (Some(place), Some(own)) = (place, &mut *self.own.borrow_mut()) {
            own.place = place;
        }
        self.pane.removeFromSuperview();
        self.pane.setHidden(false);
        ui::fill(
            &window.contentView().expect("a window has a content view"),
            &self.pane,
            (0.0, 0.0),
        );
        self.show();
        if full_screen {
            self.toggle_own(&window);
        }
        self.resized();
        library::sessions_changed();
    }

    /// Moves it back to a tab.
    pub fn move_to_tab(self: &Rc<Self>) {
        if self.is_in_tab() {
            return;
        }
        let place = self.own.borrow().as_ref().map_or(usize::MAX, |own| own.place);
        self.pane.removeFromSuperview();
        self.close_own();
        library::get(self.pane.mtm()).add_tab(self, place);
        self.show();
        library::sessions_changed();
    }

    /// AppKit may still be using the window and its delegate.
    fn close_own(&self) {
        self.close_others();
        for state in [&self.everywhere, &self.moving, &self.full, &self.leaving, &self.added] {
            state.set(false);
        }
        let own = self.own.take();
        if let Some(own) = own {
            own.window.setDelegate(None);
            own.window.close();
            let kept = MainOnly::new(own);
            on_main(move || drop(kept.take()));
        }
    }

    /// From a tab, only the desktop goes full screen, and comes back after. On all
    /// displays, if the connection says so.
    pub fn toggle_full_screen(&self) {
        let all = self.profile.borrow().screen == ScreenMode::AllMonitors;
        let can = || self.can_be_everywhere() && self.separate_spaces();
        if self.is_everywhere() || all && !self.full.get() && can() {
            return self.toggle_everywhere();
        }
        let own = self.own.borrow().as_ref().map(|own| own.window.clone());
        match own {
            Some(window) => window.toggleFullScreen(None),
            None => self.move_to_window(None, true, true),
        }
    }

    /// A question on the window, which goes with the session.
    pub fn set_sheet(&self, sheet: Option<Retained<NSWindow>>) {
        *self.sheet.borrow_mut() = sheet;
    }

    /// Says something over the desktop for a while.
    pub fn notice(&self, text: &str, details: Option<String>) {
        self.notices.show(self.id, &self.pane, text, details);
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
        self.image.borrow().clone()
    }

    /// Brings it to the front.
    pub fn show(&self) {
        self.reveal();
        self.window().makeKeyAndOrderFront(None);
        self.focus();
    }

    /// Ends it, and takes away its tab or window.
    pub fn close(&self) {
        let Some(session) = OPEN.with_borrow_mut(|open| open.remove(&self.id)) else {
            return;
        };
        self.connection.take();
        self.stop_sharing_keys();
        self.end_sheet();
        self.notices.hide();
        if self.is_in_tab() {
            library::get(self.pane.mtm()).remove_tab(self.id);
        }
        self.pane.removeFromSuperview();
        self.close_own();
        front_changed();
        library::sessions_changed();
        // What closed it may be one of its views.
        let kept = MainOnly::new(session);
        on_main(move || drop(kept.take()));
    }

    fn show_name(&self) {
        if let Some(own) = &*self.own.borrow() {
            own.window.setTitle(&NSString::from_str(&self.name()));
        }
        for window in self.other_windows() {
            window.setTitle(&NSString::from_str(&self.name()));
        }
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

    // -- Its page --------------------------------------------------------------

    fn say_busy(&self, title: &str) {
        let (id, p) = (self.id, self.profile());
        let cancel: Choice = (
            "Cancel",
            Box::new(move || {
                if let Some(session) = find(id) {
                    session.close();
                }
            }),
        );
        self.page
            .show(&avatar::of(&p, 72.0), title, &p.host_line(), true, vec![cancel]);
    }

    fn say_ended(&self, ending: &Ending) {
        let (id, p) = (self.id, self.profile());
        let with = |run: fn(&Session)| -> Box<dyn Fn()> {
            Box::new(move || {
                if let Some(session) = find(id) {
                    run(&session);
                }
            })
        };
        let mut choices: Vec<Choice> = vec![
            ("Reconnect", with(Session::reconnect)),
            (
                "Show Log",
                with(|s| {
                    show_log(&s.name());
                }),
            ),
        ];
        if p.path.is_some() {
            choices.push((
                "Edit Connection…",
                with(|s| library::get(s.pane.mtm()).edit_from(s.profile())),
            ));
        }
        // It can move between a tab and a window.
        choices.push(("Close", with(Session::close)));
        self.page
            .show(&avatar::of(&p, 72.0), ending.title, &ending.message, false, choices);
    }

    pub fn reconnect(&self) {
        if self.connection.take().is_some() {
            self.view.release_all();
            self.clipboard.ended();
            self.stop_sharing_keys();
            self.end_sheet();
        }
        self.focus();
        self.connect();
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
        self.say_busy(&format!("Connecting to {}…", p.name));

        // It has to have its size, which the desktop gets.
        if let Some(content) = self.window().contentView() {
            content.layoutSubtreeIfNeeded();
        }
        let wanted = self.wanted();
        let displays: Vec<Display> = wanted.iter().map(|(d, _)| *d).collect();
        *self.asked.borrow_mut() = wanted;
        let (width, height) = displays::size(&displays);
        let args = match args::build(&p, (width, height, displays[0].scale)) {
            Ok(args) => args,
            Err(message) => {
                return self.ended(Some(Ending {
                    title: "Couldn’t Connect",
                    message,
                }));
            }
        };
        let id = self.id;
        let started = Connection::start(args, displays, &connection::log_path(&p.name), move |msg| {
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
        let mtm = self.pane.mtm();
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
                self.page.hide();
                self.view.sync_locks();
                self.clipboard.connected(self);
                // It goes on when the desktop connects again.
                if !self.shares_keys() {
                    self.share_keys();
                }
                // The window may have changed meanwhile, and other displays can join.
                self.resized();
                self.settle();
            }
            Some(FromSession::Reconnecting) => {
                self.set_state(State::Connecting);
                self.say_busy(&format!("Connecting to {} again…", self.name()));
            }
            Some(FromSession::Pointer(pointer)) => self.set_pointer(match pointer {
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
                self.reveal();
                let sheet = prompts::certificate(mtm, &self.window(), &cert, move |accept| {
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
        ui::tell(self.pane.mtm(), Some(&self.window()), title, message);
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
        self.reveal();
        let sheet = prompts::sign_in(
            self.pane.mtm(),
            &self.window(),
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
        self.say_busy(&format!("Asking {manager} for the password…"));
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
                        session.say_busy(&format!("Connecting to {}…", p.name));
                        session.reply(&p, password);
                    }
                    Err(e) if managers::needs_proton_sign_in(&e) => {
                        session.reveal();
                        proton::sign_in(&session.window(), move |ok| {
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
                        session.reveal();
                        proton::sign_in(&session.window(), move |ok| {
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

    /// The session is over. With nothing to say, its tab or window goes too.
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
        self.set_pointer(None);
        self.end_sheet();
        self.settle();
        match ending {
            Some(ending) => self.say_ended(&ending),
            None => self.close(),
        }
    }

    // -- Picture and size ------------------------------------------------------

    fn draw(&self) {
        if self.drawing.get() {
            return;
        }
        let visible = |w: &NSWindow| w.occlusionState().contains(NSWindowOcclusionState::Visible);
        let seen = self.is_shown() && (visible(&self.window()) || self.other_windows().iter().any(|w| visible(w)));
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
        let image = self
            .picture
            .borrow()
            .as_ref()
            .and_then(|p| Some((view::image(p)?, p.width, p.height)));
        if let Some((image, width, height)) = image {
            self.show_image(&image, width, height);
            *self.image.borrow_mut() = Some(image);
        }
        self.drawn.set(Some(Instant::now()));
    }

    /// Gives each view its part of the desktop.
    fn show_image(&self, image: &CGImage, width: u32, height: u32) {
        let whole = displays::Area {
            width,
            height,
            ..Default::default()
        };
        let asked = self.asked.borrow();
        let places: Vec<Display> = asked.iter().map(|(d, _)| *d).collect();
        // Until the computer has changed the desktop, or if it doesn't, all of it is
        // in the session's own window.
        let fits = self.is_everywhere() && places.len() > 1 && displays::size(&places) == (width, height);
        let parts = if fits { displays::parts(&places) } else { Vec::new() };
        let part = |display: u32| {
            parts
                .iter()
                .zip(&*asked)
                .find(|(_, (_, id))| *id == display)
                .map(|(part, _)| *part)
        };
        self.view.show(Some((image, part(self.display()).unwrap_or(whole))));
        for other in &*self.others.borrow() {
            other.view.show(part(other.display).map(|part| (image, part)));
        }
    }

    fn set_pointer(&self, shape: Option<(u32, u32, u32, u32, Vec<u8>)>) {
        for view in self.views() {
            view.set_pointer(shape.as_ref());
        }
    }

    /// The view under the mouse, which can have left the one where a button went
    /// down. The point is on the screen.
    pub fn view_at(&self, at: NSPoint) -> Option<Retained<DesktopView>> {
        let inside = |r: NSRect| {
            at.x >= r.origin.x
                && at.y >= r.origin.y
                && at.x < r.origin.x + r.size.width
                && at.y < r.origin.y + r.size.height
        };
        self.views()
            .into_iter()
            .find(|v| v.window().is_some_and(|w| inside(w.frame())))
    }

    /// Asks for a desktop that fits, once the window has settled. A tab that isn't
    /// chosen waits until it is.
    pub fn resized(&self) {
        let count = self.resizes.get().wrapping_add(1);
        self.resizes.set(count);
        let id = self.id;
        later(RESIZE_DELAY, move || {
            let Some(session) = find(id).filter(|s| s.resizes.get() == count && s.is_connected() && s.is_shown())
            else {
                return;
            };
            // It changes once it's on all the displays it should be on.
            if !args::follows_window(&session.profile.borrow()) || session.is_everywhere() && session.is_moving() {
                return;
            }
            let wanted = session.wanted();
            if *session.asked.borrow() != wanted {
                let displays = wanted.iter().map(|(d, _)| *d).collect();
                *session.asked.borrow_mut() = wanted;
                session.send(&ToSession::LayOut { displays });
                // The parts may be others of the same desktop.
                session.draw();
            }
        });
    }
}

/// A place of this size in the middle of an area.
fn rect_center(area: NSRect, size: NSSize) -> NSRect {
    let x = area.origin.x + (area.size.width - size.width) / 2.0;
    let y = area.origin.y + (area.size.height - size.height) / 2.0;
    NSRect::new(NSPoint::new(x, y), size)
}

define_class!(
    /// Looks after a window of a session's own. It has the session's number, and the
    /// display's if it's not the main one.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPSessionDelegate"]
    #[ivars = (u32, Option<u32>)]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSWindowDelegate for Delegate {
        /// A session from a tab goes back to one, unless it's over.
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, _: &NSWindow) -> bool {
            let (id, _) = *self.ivars();
            on_main(move || {
                let Some(session) = find(id) else { return };
                let returns = session.own.borrow().as_ref().is_some_and(|own| own.returns);
                if returns && !matches!(session.state(), State::Ended(_)) {
                    session.move_to_tab();
                } else {
                    session.close();
                }
            });
            false
        }

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn did_enter_full_screen(&self, _: &NSNotification) {
            let (id, display) = *self.ivars();
            on_main(move || {
                let Some(session) = find(id) else { return };
                if display.is_none() {
                    session.notice("Press Control-Command-F to leave full screen", None);
                }
                session.moved(display, true);
            });
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn did_exit_full_screen(&self, _: &NSNotification) {
            let (id, display) = *self.ivars();
            on_main(move || {
                let Some(session) = find(id) else { return };
                session.moved(display, false);
                let back = display.is_none()
                    && session.own.borrow().as_ref().is_some_and(|own| own.only_full_screen);
                if back {
                    session.move_to_tab();
                }
            });
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _: &NSNotification) {
            front_changed();
        }

        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _: &NSNotification) {
            let (id, _) = *self.ivars();
            if find(id).is_some_and(|s| s.is_everywhere()) {
                // Its window on another display may be next.
                on_main(front_changed);
            } else {
                front_left();
            }
        }

        #[unsafe(method(windowWillEnterFullScreen:))]
        fn will_enter_full_screen(&self, _: &NSNotification) {
            self.moves();
        }

        #[unsafe(method(windowWillExitFullScreen:))]
        fn will_exit_full_screen(&self, _: &NSNotification) {
            self.moves();
        }

        #[unsafe(method(windowDidFailToEnterFullScreen:))]
        fn did_fail_to_enter_full_screen(&self, _: &NSWindow) {
            self.failed(false);
        }

        #[unsafe(method(windowDidFailToExitFullScreen:))]
        fn did_fail_to_exit_full_screen(&self, _: &NSWindow) {
            self.failed(true);
        }

        /// It's on another display.
        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn did_change_backing_properties(&self, _: &NSNotification) {
            if let Some(session) = find(self.ivars().0) {
                session.resized();
            }
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, id: u32, display: Option<u32>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars((id, display));
        unsafe { msg_send![super(this), init] }
    }

    fn moves(&self) {
        let (id, display) = *self.ivars();
        if let Some(session) = find(id) {
            session.moves(display);
        }
    }

    fn failed(&self, full: bool) {
        let (id, display) = *self.ivars();
        eprintln!("plainrdp: macOS couldn't change full screen");
        on_main(move || {
            if let Some(session) = find(id) {
                session.moved(display, full);
            }
        });
    }
}
