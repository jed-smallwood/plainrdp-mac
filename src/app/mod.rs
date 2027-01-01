//! The app itself: its menus, and what they do.

mod avatar;
mod clipboard;
mod connection;
mod editor;
mod keychain;
mod keys;
mod library;
mod notice;
mod overview;
mod page;
mod prompts;
mod proton;
mod tabs;
mod ui;
mod view;
mod window;

use std::cell::Cell;
use std::path::PathBuf;
use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSBackingStoreType, NSControlStateValueOff, NSControlStateValueOn,
    NSEventModifierFlags, NSMenu, NSMenuDelegate, NSMenuItem, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSArray, NSNotification, NSObject, NSPoint, NSRect, NSSize, NSString, NSURL, ns_string};

pub fn run(host: Option<String>) {
    let mtm = MainThreadMarker::new().expect("the app starts on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    // The tabs are the app's own.
    NSWindow::setAllowsAutomaticWindowTabbing(false, mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let delegate = Delegate::new(mtm, host);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.setMainMenu(Some(&main_menu(mtm, &app, &delegate)));
    app.run();
}

// -- The main thread -------------------------------------------------------------

/// Runs something on the main thread, once what it's doing is done.
fn on_main(run: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(run);
}

/// The same, after a while.
fn later(wait: Duration, run: impl FnOnce() + Send + 'static) {
    let when = DispatchTime::try_from(wait).unwrap_or(DispatchTime::NOW);
    let _ = DispatchQueue::main().after(when, run);
}

/// Something of the main thread's that passes through another on its way back.
struct MainOnly<T>(Option<T>);

// SAFETY: elsewhere it can only be moved. Dropping it there leaks what it holds.
unsafe impl<T> Send for MainOnly<T> {}

impl<T> MainOnly<T> {
    fn new(value: T) -> Self {
        Self(Some(value))
    }

    fn take(mut self) -> T {
        assert!(MainThreadMarker::new().is_some(), "it belongs to the main thread");
        self.0.take().expect("it's only taken once")
    }
}

impl<T> Drop for MainOnly<T> {
    fn drop(&mut self) {
        if MainThreadMarker::new().is_none() {
            std::mem::forget(self.0.take());
        }
    }
}

// -- The app ----------------------------------------------------------------------

struct Ivars {
    /// A computer or connection given on the command line.
    host: Option<String>,
    /// Files were opened, which is reason enough to start.
    opened: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _: &NSNotification) {
            let library = library::get(self.mtm());
            match &self.ivars().host {
                Some(name) => window::open(self.mtm(), &library::find(name)),
                None if !self.ivars().opened.get() => library.show(),
                None => {}
            }
            NSApplication::sharedApplication(self.mtm()).activate();
        }

        /// The Dock icon was clicked.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _: &NSApplication, visible: bool) -> bool {
            if !visible {
                library::get(self.mtm()).show();
            }
            true
        }

        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        fn supports_secure_restorable_state(&self, _: &NSApplication) -> bool {
            true
        }

        /// `.rdp` files opened from the Finder become connections. They could be
        /// from anyone, so they aren't connected to at once.
        #[unsafe(method(application:openURLs:))]
        fn open_urls(&self, _: &NSApplication, urls: &NSArray<NSURL>) {
            self.ivars().opened.set(true);
            let paths: Vec<PathBuf> =
                urls.iter().filter_map(|u| u.path()).map(|p| PathBuf::from(p.to_string())).collect();
            let library = library::get(self.mtm());
            library.show();
            library.import_files(&paths);
        }

        #[unsafe(method(applicationDidChangeScreenParameters:))]
        fn did_change_screen_parameters(&self, _: &NSNotification) {
            // macOS moves windows off a display that's gone first.
            later(Duration::from_secs(1), window::screens_changed);
        }

        /// Closes what sharing SSH keys left open, on both computers.
        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _: &NSNotification) {
            for session in window::all() {
                session.stop_sharing_keys();
            }
        }

        /// Ending sessions takes more than a slip of the finger.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _: &NSApplication) -> NSApplicationTerminateReply {
            let open = window::all().iter().filter(|s| s.is_connected()).count();
            if open == 0 {
                return NSApplicationTerminateReply::TerminateNow;
            }
            let alert = NSAlert::new(self.mtm());
            alert.setMessageText(ns_string!("Quit PlainRDP?"));
            alert.setInformativeText(&NSString::from_str(&match open {
                1 => "This disconnects a session. Its apps usually keep running on the computer.".to_string(),
                n => format!("This disconnects {n} sessions. Their apps usually keep running on the computers."),
            }));
            alert.addButtonWithTitle(ns_string!("Quit"));
            alert.addButtonWithTitle(ns_string!("Cancel"));
            if alert.runModal() == NSAlertFirstButtonReturn {
                NSApplicationTerminateReply::TerminateNow
            } else {
                NSApplicationTerminateReply::TerminateCancel
            }
        }
    }

    unsafe impl NSMenuDelegate for Delegate {
        /// The Overview's part of the View menu.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            menu.removeAllItems();
            library::get(self.mtm());
            library::fill_background_menu(menu);
        }
    }

    impl Delegate {
        #[unsafe(method(newConnection:))]
        fn new_connection(&self, _: Option<&AnyObject>) {
            library::get(self.mtm()).new_connection();
        }

        #[unsafe(method(quickConnect:))]
        fn quick_connect(&self, _: Option<&AnyObject>) {
            library::get(self.mtm()).focus_quick_connect();
        }

        #[unsafe(method(showOverview:))]
        fn show_overview(&self, _: Option<&AnyObject>) {
            library::get(self.mtm()).show_overview();
        }

        /// The tab, or a window without one.
        #[unsafe(method(closeTab:))]
        fn close_tab(&self, _: Option<&AnyObject>) {
            let library = library::get(self.mtm());
            let key = NSApplication::sharedApplication(self.mtm()).keyWindow();
            match key {
                Some(key) if key == library.window => library.close_shown(),
                Some(key) => key.performClose(None),
                None => {}
            }
        }

        #[unsafe(method(nextTab:))]
        fn next_tab(&self, _: Option<&AnyObject>) {
            library::get(self.mtm()).step(1);
        }

        #[unsafe(method(previousTab:))]
        fn previous_tab(&self, _: Option<&AnyObject>) {
            library::get(self.mtm()).step(-1);
        }

        #[unsafe(method(toggleAvatars:))]
        fn toggle_avatars(&self, _: Option<&AnyObject>) {
            library::get(self.mtm()).toggle_compact();
        }

        #[unsafe(method(importConnections:))]
        fn import_connections(&self, _: Option<&AnyObject>) {
            library::get(self.mtm()).import();
        }

        #[unsafe(method(editConnection:))]
        fn edit_connection(&self, _: Option<&AnyObject>) {
            library::get(self.mtm()).with_selected(library::Library::edit);
        }

        #[unsafe(method(exportConnection:))]
        fn export_connection(&self, _: Option<&AnyObject>) {
            library::get(self.mtm()).with_selected(library::Library::export);
        }

        #[unsafe(method(deleteConnection:))]
        fn delete_connection(&self, _: Option<&AnyObject>) {
            library::get(self.mtm()).with_selected(library::Library::delete);
        }

        /// Keeps the computer in front as a connection.
        #[unsafe(method(saveConnection:))]
        fn save_connection(&self, _: Option<&AnyObject>) {
            if let Some(p) = self.unsaved() {
                let library = library::get(self.mtm());
                library.show();
                library.edit(p);
            }
        }

        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            match item.action() {
                Some(a) if [sel!(editConnection:), sel!(exportConnection:), sel!(deleteConnection:)].contains(&a) => {
                    library::get(self.mtm()).has_selection()
                }
                Some(a) if [sel!(nextTab:), sel!(previousTab:)].contains(&a) => library::get(self.mtm()).has_tabs(),
                Some(a) if a == sel!(toggleAvatars:) => {
                    let on = library::get(self.mtm()).is_compact();
                    item.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
                    true
                }
                Some(a) if a == sel!(saveConnection:) => self.unsaved().is_some(),
                _ => true,
            }
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, host: Option<String>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            host,
            opened: Cell::new(false),
        });
        unsafe { msg_send![super(this), init] }
    }

    /// The connection in front, if it isn't saved.
    fn unsaved(&self) -> Option<crate::profile::Profile> {
        window::in_front().map(|s| s.profile()).filter(|p| p.path.is_none())
    }
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

/// A window that Rust owns, rather than itself.
fn new_window(mtm: MainThreadMarker, size: NSSize, style: NSWindowStyleMask) -> Retained<NSWindow> {
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), size),
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: closing it mustn't release what Retained will.
    unsafe { window.setReleasedWhenClosed(false) };
    window
}

/// The usual menus. Items go to whatever has the focus; in a session, the
/// view takes most shortcuts before they get here.
fn main_menu(mtm: MainThreadMarker, app: &NSApplication, delegate: &Delegate) -> Retained<NSMenu> {
    use NSEventModifierFlags as Mod;
    let command = Mod::Command;
    let item = |menu: &NSMenu, title: &str, action: Sel, key: &str, mods: Mod| {
        let item = unsafe {
            menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            )
        };
        item.setKeyEquivalentModifierMask(mods);
    };
    let bar = NSMenu::new(mtm);
    let menu = |title: &str| {
        let title = NSString::from_str(title);
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &title);
        let holder = NSMenuItem::new(mtm);
        holder.setTitle(&title);
        holder.setSubmenu(Some(&menu));
        bar.addItem(&holder);
        menu
    };
    let line = |menu: &NSMenu| menu.addItem(&NSMenuItem::separatorItem(mtm));

    let m = menu("PlainRDP");
    item(&m, "About PlainRDP", sel!(orderFrontStandardAboutPanel:), "", command);
    line(&m);
    item(&m, "Hide PlainRDP", sel!(hide:), "h", command);
    item(
        &m,
        "Hide Others",
        sel!(hideOtherApplications:),
        "h",
        command | Mod::Option,
    );
    item(&m, "Show All", sel!(unhideAllApplications:), "", command);
    line(&m);
    item(&m, "Quit PlainRDP", sel!(terminate:), "q", command);

    let m = menu("File");
    item(&m, "New Connection…", sel!(newConnection:), "n", command);
    item(&m, "Connect to Computer…", sel!(quickConnect:), "l", command);
    item(&m, "Import…", sel!(importConnections:), "o", command);
    item(&m, "Save as Connection…", sel!(saveConnection:), "s", command);
    line(&m);
    item(&m, "Edit Connection…", sel!(editConnection:), "e", command);
    item(&m, "Export Connection…", sel!(exportConnection:), "", command);
    item(&m, "Delete Connection…", sel!(deleteConnection:), "", command);
    line(&m);
    item(&m, "Close Tab", sel!(closeTab:), "w", command);
    item(&m, "Close Window", sel!(performClose:), "W", command);

    let m = menu("Edit");
    item(&m, "Undo", sel!(undo:), "z", command);
    item(&m, "Redo", sel!(redo:), "z", command | Mod::Shift);
    line(&m);
    item(&m, "Cut", sel!(cut:), "x", command);
    item(&m, "Copy", sel!(copy:), "c", command);
    item(&m, "Paste", sel!(paste:), "v", command);
    item(&m, "Select All", sel!(selectAll:), "a", command);

    let m = menu("View");
    item(&m, "Toggle Sidebar", sel!(toggleSidebar:), "s", command | Mod::Control);
    item(&m, "Show Only Avatars", sel!(toggleAvatars:), "", command);
    let backdrop = NSMenuItem::new(mtm);
    backdrop.setTitle(ns_string!("Overview Background"));
    let choices = NSMenu::new(mtm);
    choices.setDelegate(Some(ProtocolObject::from_ref(delegate)));
    backdrop.setSubmenu(Some(&choices));
    m.addItem(&backdrop);
    line(&m);
    item(
        &m,
        "Enter Full Screen",
        sel!(toggleFullScreen:),
        "f",
        command | Mod::Control,
    );
    item(&m, "Use All Displays", sel!(toggleAllDisplays:), "", command);

    let m = menu("Session");
    item(
        &m,
        "Type Desktop Login",
        sel!(typeDesktopLogin:),
        "l",
        command | Mod::Option,
    );
    line(&m);
    item(&m, "Send Ctrl+Alt+Del", sel!(sendCtrlAltDel:), "", command);
    item(&m, "Press Windows Key", sel!(pressWindowsKey:), "", command);
    line(&m);
    item(&m, "Move to New Window", sel!(moveSession:), "", command);
    item(&m, "Show Log", sel!(showSessionLog:), "", command);
    item(&m, "Reconnect", sel!(reconnectSession:), "", command);
    item(&m, "Disconnect", sel!(disconnectSession:), "", command);

    let m = menu("Window");
    item(&m, "Minimize", sel!(performMiniaturize:), "m", command);
    item(&m, "Zoom", sel!(performZoom:), "", command);
    line(&m);
    item(&m, "Overview", sel!(showOverview:), "o", command | Mod::Control);
    item(&m, "Show Previous Tab", sel!(previousTab:), "{", command);
    item(&m, "Show Next Tab", sel!(nextTab:), "}", command);
    line(&m);
    item(&m, "Bring All to Front", sel!(arrangeInFront:), "", command);
    app.setWindowsMenu(Some(&m));
    bar
}
