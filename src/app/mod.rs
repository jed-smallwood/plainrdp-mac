//! The app itself: its menus, and the window that asks where to connect.

mod connection;
mod prompts;
mod view;
mod window;

use std::cell::OnceCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSBackingStoreType, NSButton,
    NSEventModifierFlags, NSMenu, NSMenuItem, NSTextField, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSNotification, NSObject, NSPoint, NSRect, NSSize, NSString, ns_string};

pub fn run(host: Option<String>) {
    let mtm = MainThreadMarker::new().expect("the app starts on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let delegate = Delegate::new(mtm, host);
    app.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*delegate)));
    app.setMainMenu(Some(&main_menu(mtm, &app)));
    app.run();
}

struct Ivars {
    /// A computer given on the command line.
    host: Option<String>,
    window: OnceCell<Retained<NSWindow>>,
    field: OnceCell<Retained<NSTextField>>,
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
            match &self.ivars().host {
                Some(host) => window::open(self.mtm(), host),
                None => self.show_connect(),
            }
            NSApplication::sharedApplication(self.mtm()).activate();
        }

        /// The Dock icon was clicked.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _: &NSApplication, visible: bool) -> bool {
            if !visible {
                self.show_connect();
            }
            true
        }

        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        fn supports_secure_restorable_state(&self, _: &NSApplication) -> bool {
            true
        }
    }

    impl Delegate {
        #[unsafe(method(newConnection:))]
        fn new_connection(&self, _: Option<&AnyObject>) {
            self.show_connect();
        }

        #[unsafe(method(connect:))]
        fn connect(&self, _: Option<&AnyObject>) {
            let (Some(window), Some(field)) = (self.ivars().window.get(), self.ivars().field.get()) else { return };
            let host = field.stringValue().to_string();
            let host = host.trim();
            if host.is_empty() {
                window.makeFirstResponder(Some(field));
                return;
            }
            window.orderOut(None);
            window::open(self.mtm(), host);
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, host: Option<String>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            host,
            window: OnceCell::new(),
            field: OnceCell::new(),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn show_connect(&self) {
        let window = self.ivars().window.get_or_init(|| self.connect_window());
        window.makeKeyAndOrderFront(None);
        if let Some(field) = self.ivars().field.get() {
            window.makeFirstResponder(Some(field));
        }
    }

    fn connect_window(&self) -> Retained<NSWindow> {
        let mtm = self.mtm();
        let window = new_window(
            mtm,
            NSSize::new(420.0, 116.0),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable,
        );
        window.setTitle(ns_string!("Connect to a Computer"));

        let label = NSTextField::labelWithString(ns_string!("Computer:"), mtm);
        label.setFrame(rect(20.0, 71.0, 74.0, 17.0));
        let field = NSTextField::textFieldWithString(ns_string!(""), mtm);
        field.setFrame(rect(98.0, 67.0, 302.0, 24.0));
        field.setPlaceholderString(Some(ns_string!("Name or address")));
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(ns_string!("Connect"), Some(self), Some(sel!(connect:)), mtm)
        };
        button.setFrame(rect(304.0, 14.0, 102.0, 32.0));
        button.setKeyEquivalent(ns_string!("\r"));

        let content = window.contentView().expect("a window has a content view");
        content.addSubview(&label);
        content.addSubview(&field);
        content.addSubview(&button);
        window.center();
        let _ = self.ivars().field.set(field);
        window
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
fn main_menu(mtm: MainThreadMarker, app: &NSApplication) -> Retained<NSMenu> {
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
    line(&m);
    item(&m, "Close Window", sel!(performClose:), "w", command);

    let m = menu("Edit");
    item(&m, "Undo", sel!(undo:), "z", command);
    item(&m, "Redo", sel!(redo:), "z", command | Mod::Shift);
    line(&m);
    item(&m, "Cut", sel!(cut:), "x", command);
    item(&m, "Copy", sel!(copy:), "c", command);
    item(&m, "Paste", sel!(paste:), "v", command);
    item(&m, "Select All", sel!(selectAll:), "a", command);

    let m = menu("View");
    item(
        &m,
        "Enter Full Screen",
        sel!(toggleFullScreen:),
        "f",
        command | Mod::Control,
    );

    let m = menu("Session");
    item(&m, "Send Ctrl+Alt+Del", sel!(sendCtrlAltDel:), "", command);
    item(&m, "Press Windows Key", sel!(pressWindowsKey:), "", command);

    let m = menu("Window");
    item(&m, "Minimize", sel!(performMiniaturize:), "m", command);
    item(&m, "Zoom", sel!(performZoom:), "", command);
    line(&m);
    item(&m, "Bring All to Front", sel!(arrangeInFront:), "", command);
    app.setWindowsMenu(Some(&m));
    bar
}
