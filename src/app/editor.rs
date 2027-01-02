//! The sheet that edits a connection.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSButton, NSCellImagePosition, NSControlStateValueOff, NSControlStateValueOn,
    NSControlTextEditingDelegate, NSGridCellPlacement, NSGridRowAlignment, NSGridView, NSImageView, NSPopUpButton,
    NSSecureTextField, NSTabView, NSTabViewItem, NSTextField, NSTextFieldDelegate, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSArray, NSNotification, NSObject, NSSize, ns_string};

use super::{avatar, keychain, new_window, proton, ui};
use crate::managers::{self, Manager};
use crate::profile::{self, Audio, CertPolicy, DesktopLogin, Network, PALETTE, Profile, ScreenMode};

const FIELD: f64 = 300.0;

/// Desktop sizes offered; others come from a `.rdp` file.
const SIZES: &[(u32, u32)] = &[(1280, 720), (1600, 900), (1920, 1080), (2560, 1440), (3840, 2160)];

/// The passwords typed, for the keychain. Empty to forget one.
pub struct Passwords {
    pub sign_in: String,
    pub desktop: String,
}

/// Where a password comes from, and the fields for it.
struct Source {
    /// The choices before the password managers.
    own: usize,
    choice: Retained<NSPopUpButton>,
    item: Retained<NSTextField>,
    pick: Retained<NSButton>,
}

impl Source {
    fn new(mtm: MainThreadMarker, own: &[&str], chosen: usize, reference: &str) -> Self {
        let mut choices = own.to_vec();
        choices.extend(Manager::ALL.map(Manager::name));
        let chosen = match Manager::of(reference) {
            Some(m) => own.len() + Manager::ALL.iter().position(|x| *x == m).unwrap_or(0),
            None => chosen,
        };
        Self {
            own: own.len(),
            choice: ui::popup(mtm, &choices, chosen),
            item: field(mtm, reference, ""),
            pick: ui::button(mtm, "Choose…", || {}),
        }
    }

    fn chosen(&self) -> usize {
        self.choice.indexOfSelectedItem().max(0) as usize
    }

    fn manager(&self) -> Option<Manager> {
        self.chosen()
            .checked_sub(self.own)
            .and_then(|i| Manager::ALL.get(i).copied())
    }

    /// The item, or what's wrong with it.
    fn reference(&self, manager: Manager) -> Result<String, String> {
        let reference = self.item.stringValue().to_string().trim().to_string();
        manager.check(&reference).map(|()| reference)
    }
}

pub struct Editor {
    window: Retained<NSWindow>,
    parent: Retained<NSWindow>,
    tabs: Retained<NSTabView>,
    delegate: RefCell<Option<Retained<Delegate>>>,
    original: Profile,
    on_save: Box<dyn Fn(Profile, Passwords) -> Result<(), String>>,

    face: Retained<NSImageView>,
    /// A new picture; an empty path takes the old one away.
    picture: RefCell<Option<PathBuf>>,
    /// As in `Profile`.
    color: RefCell<String>,
    swatches: Vec<(&'static str, Retained<NSButton>)>,
    name: Retained<NSTextField>,
    /// The name is the computer's until the user gives another.
    names_itself: Cell<bool>,
    host: Retained<NSTextField>,
    user: Retained<NSTextField>,
    source: Source,
    password: Retained<NSSecureTextField>,
    desktop: Source,
    desktop_user: Retained<NSTextField>,
    desktop_password: Retained<NSSecureTextField>,
    password_only: Retained<NSButton>,

    mode: Retained<NSPopUpButton>,
    in_tab: Retained<NSButton>,
    size: Retained<NSPopUpButton>,
    sizes: Vec<Option<(u32, u32)>>,
    dynamic: Retained<NSButton>,
    depth: Retained<NSPopUpButton>,
    audio: Retained<NSPopUpButton>,
    clipboard: Retained<NSButton>,
    home: Retained<NSButton>,
    microphone: Retained<NSButton>,
    printers: Retained<NSButton>,
    network: Retained<NSPopUpButton>,
    gateway: Retained<NSTextField>,
    certificates: Retained<NSPopUpButton>,
    extra: Retained<NSTextField>,
    ssh_keys: Retained<NSButton>,
    ssh_host: Retained<NSTextField>,
    ssh_user: Retained<NSTextField>,
    remove: Retained<NSButton>,
    save: Retained<NSButton>,
    /// Rows that come and go.
    grid: RefCell<Option<Retained<NSGridView>>>,
    desktop_grid: RefCell<Option<Retained<NSGridView>>>,
}

fn field(mtm: MainThreadMarker, value: &str, placeholder: &str) -> Retained<NSTextField> {
    let field = NSTextField::textFieldWithString(&ui::text(value), mtm);
    field.setPlaceholderString(Some(&ui::text(placeholder)));
    ui::size(&field, Some(FIELD), None);
    field
}

fn secret(mtm: MainThreadMarker, value: Option<String>, placeholder: &str) -> Retained<NSSecureTextField> {
    let field = NSSecureTextField::new(mtm);
    field.setStringValue(&ui::text(&value.unwrap_or_default()));
    field.setPlaceholderString(Some(&ui::text(placeholder)));
    ui::size(&field, Some(FIELD), None);
    field
}

fn checkbox(mtm: MainThreadMarker, title: &str, on: bool) -> Retained<NSButton> {
    let button = unsafe { NSButton::checkboxWithTitle_target_action(&ui::text(title), None, None, mtm) };
    button.setState(if on {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    button
}

fn is_on(button: &NSButton) -> bool {
    button.state() == NSControlStateValueOn
}

fn value(field: &NSTextField) -> String {
    field.stringValue().to_string().trim().to_string()
}

fn index(popup: &NSPopUpButton) -> usize {
    popup.indexOfSelectedItem().max(0) as usize
}

/// Labels on the left, controls on the right, as in the Mac's settings.
fn form(mtm: MainThreadMarker, rows: &[(&str, &NSView)]) -> Retained<NSGridView> {
    let rows: Vec<Retained<NSArray<NSView>>> = rows
        .iter()
        .map(|(title, control)| {
            let label = ui::label(mtm, title);
            NSArray::from_slice(&[&*label as &NSView, *control])
        })
        .collect();
    let grid = NSGridView::gridViewWithViews(&NSArray::from_retained_slice(&rows), mtm);
    grid.setRowSpacing(9.0);
    grid.setColumnSpacing(8.0);
    grid.setRowAlignment(NSGridRowAlignment::FirstBaseline);
    grid.columnAtIndex(0).setXPlacement(NSGridCellPlacement::Trailing);
    grid.columnAtIndex(0).setWidth(130.0);
    grid
}

/// Opens the editor on a window. `on_save` can refuse with a reason.
pub fn open(
    parent: &NSWindow,
    p: &Profile,
    title: &str,
    on_save: impl Fn(Profile, Passwords) -> Result<(), String> + 'static,
) {
    let mtm = parent.mtm();
    let window = new_window(mtm, NSSize::new(520.0, 560.0), NSWindowStyleMask::Titled);
    window.setTitle(&ui::text(title));

    let mut sizes = vec![None];
    sizes.extend(SIZES.iter().copied().map(Some));
    if !sizes.contains(&p.size) {
        sizes.push(p.size);
    }
    let size_names: Vec<String> = sizes
        .iter()
        .map(|s| s.map_or("Fit the Window".into(), |(w, h)| format!("{w} × {h}")))
        .collect();
    let size_names: Vec<&str> = size_names.iter().map(String::as_str).collect();
    let chosen_size = sizes.iter().position(|s| *s == p.size).unwrap_or(0);

    let stored = p.password_ref.is_empty().then(|| keychain::password(p)).flatten();
    let own = p.desktop_login == DesktopLogin::Own;
    let stored_desktop = own.then(|| keychain::desktop_password(&p.id)).flatten();
    let desktop_reference = match &p.desktop_login {
        DesktopLogin::Manager(r) => r.as_str(),
        _ => "",
    };

    let editor = Rc::new(Editor {
        window,
        parent: parent.retain_window(),
        tabs: NSTabView::new(mtm),
        delegate: RefCell::default(),
        original: p.clone(),
        on_save: Box::new(on_save),
        face: ui::image_view(mtm, &avatar::of(p, 64.0), 64.0),
        picture: RefCell::default(),
        color: RefCell::new(p.color.clone()),
        swatches: PALETTE
            .iter()
            .map(|name| {
                let title = ui::text(&(name[..1].to_uppercase() + &name[1..]));
                let swatch = ui::button(mtm, "", || {});
                swatch.setBordered(false);
                swatch.setImagePosition(NSCellImagePosition::ImageOnly);
                swatch.setToolTip(Some(&title));
                swatch.setAccessibilityLabel(Some(&title));
                (*name, swatch)
            })
            .collect(),
        name: field(mtm, &p.name, "Optional"),
        names_itself: Cell::new(p.name.is_empty() || p.name == p.host),
        host: field(mtm, &p.host, "Name or address"),
        user: field(mtm, &p.display_user(), "Name or DOMAIN\\name"),
        source: Source::new(mtm, &["Keychain"], 0, &p.password_ref),
        password: secret(mtm, stored, "Ask each time"),
        desktop: Source::new(mtm, &["None", "Keychain"], own as usize, desktop_reference),
        desktop_user: field(mtm, &p.desktop_user, ""),
        desktop_password: secret(mtm, stored_desktop, ""),
        // On by default: GNOME's login screen lists users.
        password_only: checkbox(
            mtm,
            "Type only the password",
            p.desktop_login == DesktopLogin::None || p.desktop_password_only,
        ),
        mode: ui::popup(
            mtm,
            &["Window", "Full Screen", "Full Screen on All Displays"],
            match p.screen {
                ScreenMode::Window => 0,
                ScreenMode::Fullscreen => 1,
                ScreenMode::AllMonitors => 2,
            },
        ),
        in_tab: checkbox(mtm, "Open in a tab with other sessions", !p.separate_window),
        size: ui::popup(mtm, &size_names, chosen_size),
        sizes,
        dynamic: checkbox(mtm, "Follow the window when it’s resized", p.dynamic_resolution),
        depth: ui::popup(
            mtm,
            &["Best Quality (32-bit)", "True Color (24-bit)", "High Color (16-bit)"],
            match p.color_depth {
                24 => 1,
                16 => 2,
                _ => 0,
            },
        ),
        audio: ui::popup(
            mtm,
            &["Play on This Mac", "Play on the Computer", "Don’t Play"],
            match p.audio {
                Audio::Local => 0,
                Audio::Remote => 1,
                Audio::Off => 2,
            },
        ),
        clipboard: checkbox(mtm, "Copy and paste between computers", p.clipboard),
        home: checkbox(mtm, "Show my home folder as a drive there", p.share_home),
        microphone: checkbox(mtm, "Let the computer use my microphone", p.microphone),
        printers: checkbox(mtm, "Printers", p.printers),
        network: ui::popup(
            mtm,
            &["Detect Automatically", "Local Network", "Broadband", "Slow Connection"],
            match p.network {
                Network::Auto => 0,
                Network::Lan => 1,
                Network::Broadband => 2,
                Network::Modem => 3,
            },
        ),
        gateway: field(mtm, &p.gateway, "None"),
        certificates: ui::popup(
            mtm,
            &[
                "Ask When New or Changed",
                "Trust the First Time",
                "Accept Any (Insecure)",
            ],
            match p.certificates {
                CertPolicy::Ask => 0,
                CertPolicy::TrustFirstUse => 1,
                CertPolicy::Ignore => 2,
            },
        ),
        extra: field(mtm, &p.extra_args, "Such as /gfx:AVC444"),
        ssh_keys: checkbox(mtm, "Git there can use this Mac’s keys", p.ssh_keys),
        ssh_host: field(mtm, &p.ssh_host, "Only if it isn’t the computer’s own"),
        ssh_user: field(mtm, &p.ssh_user, "Only if it’s another one"),
        remove: ui::button(mtm, "Remove", || {}),
        save: ui::button(mtm, "Save", || {}),
        grid: RefCell::default(),
        desktop_grid: RefCell::default(),
    });
    editor.lay_out(mtm);
    editor.wire(mtm);
    editor.update();

    let first = if p.host.is_empty() { &editor.host } else { &editor.name };
    editor.window.setInitialFirstResponder(Some(first));
    // The sheet keeps the editor, through its delegate, until it's closed.
    parent.beginSheet_completionHandler(&editor.window, None);
}

/// Because `retain` needs the trait in scope, and is easily confused with others.
trait RetainWindow {
    fn retain_window(&self) -> Retained<NSWindow>;
}

impl RetainWindow for NSWindow {
    fn retain_window(&self) -> Retained<NSWindow> {
        objc2::Message::retain(self)
    }
}

impl Editor {
    fn lay_out(&self, mtm: MainThreadMarker) {
        let choose = ui::button(mtm, "Choose Picture…", || {});
        choose.setTag(1);
        self.remove.setTag(2);
        let pictures = ui::stack(mtm, false, 8.0, &[&choose, &self.remove]);
        let swatches: Vec<&NSView> = self.swatches.iter().map(|(_, s)| &***s as &NSView).collect();
        let swatches = ui::stack(mtm, false, 2.0, &swatches);
        let looks = ui::stack(mtm, true, 8.0, &[&pictures, &swatches]);
        let face = ui::stack(mtm, false, 14.0, &[&self.face, &looks]);
        let (item, desktop_item) = (
            ui::stack(mtm, false, 8.0, &[&self.source.item, &self.source.pick]),
            ui::stack(mtm, false, 8.0, &[&self.desktop.item, &self.desktop.pick]),
        );
        for source in [&self.source, &self.desktop] {
            ui::size(&source.item, None, None);
        }

        let general = form(
            mtm,
            &[
                ("Picture:", &face),
                ("Computer:", &self.host),
                ("Name:", &self.name),
                ("User name:", &self.user),
                ("Password from:", &self.source.choice),
                ("Password:", &self.password),
                ("Item:", &item),
            ],
        );
        general.rowAtIndex(0).setRowAlignment(NSGridRowAlignment::None);
        general.rowAtIndex(0).setYPlacement(NSGridCellPlacement::Center);
        general.rowAtIndex(0).setBottomPadding(6.0);
        let desktop_note = ui::note(
            mtm,
            "For a login screen inside the remote desktop, such as GNOME’s. Session › Type Desktop Login, or \
             Option+Cmd+L, types it there.",
            FIELD,
        );
        let desktop = form(
            mtm,
            &[
                ("Desktop login:", &self.desktop.choice),
                ("", &self.password_only),
                ("User name:", &self.desktop_user),
                ("Password:", &self.desktop_password),
                ("Item:", &desktop_item),
                ("", &desktop_note),
            ],
        );
        let screen = form(
            mtm,
            &[
                ("Open in:", &self.mode),
                ("", &self.in_tab),
                ("Desktop size:", &self.size),
                ("", &self.dynamic),
                ("Colors:", &self.depth),
            ],
        );
        let drive_note = ui::note(
            mtm,
            "The computer can then read and change the files in your home folder. macOS may ask you first.",
            FIELD,
        );
        let devices = form(
            mtm,
            &[
                ("Sound:", &self.audio),
                ("", &self.microphone),
                ("Share:", &self.clipboard),
                ("", &self.printers),
                ("", &self.home),
                ("", &drive_note),
            ],
        );
        let ssh_note = ui::note(
            mtm,
            "For a Linux computer with an SSH server, while you’re connected. The keys stay on this Mac, and PlainRDP \
             says when one is used. Leave it off for computers you don’t trust with that.",
            FIELD,
        );
        let advanced = form(
            mtm,
            &[
                ("Connection:", &self.network),
                ("Gateway:", &self.gateway),
                ("Certificates:", &self.certificates),
                ("FreeRDP options:", &self.extra),
                ("SSH keys:", &self.ssh_keys),
                ("SSH address:", &self.ssh_host),
                ("SSH user name:", &self.ssh_user),
                ("", &ssh_note),
            ],
        );
        let pages: [(&str, Vec<&NSView>); 4] = [
            ("General", vec![&general, &desktop]),
            ("Display", vec![&screen]),
            ("Devices", vec![&devices]),
            ("Advanced", vec![&advanced]),
        ];
        for (title, forms) in pages {
            let page = NSView::new(mtm);
            let stack = ui::stack(mtm, true, 20.0, &forms);
            stack.setTranslatesAutoresizingMaskIntoConstraints(false);
            page.addSubview(&stack);
            stack
                .topAnchor()
                .constraintEqualToAnchor_constant(&page.topAnchor(), 16.0)
                .setActive(true);
            stack
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&page.leadingAnchor(), 8.0)
                .setActive(true);
            let item = NSTabViewItem::new();
            item.setLabel(&ui::text(title));
            item.setView(Some(&page));
            self.tabs.addTabViewItem(&item);
        }

        let content = self.window.contentView().expect("a window has a content view");
        let cancel = ui::button(mtm, "Cancel", || {});
        cancel.setTag(3);
        cancel.setKeyEquivalent(ns_string!("\u{1b}"));
        self.save.setKeyEquivalent(ns_string!("\r"));
        let buttons = ui::stack(mtm, false, 10.0, &[&cancel, &self.save]);
        for button in [&cancel, &self.save] {
            button
                .widthAnchor()
                .constraintGreaterThanOrEqualToConstant(84.0)
                .setActive(true);
        }
        for view in [&*self.tabs as &NSView, &buttons] {
            view.setTranslatesAutoresizingMaskIntoConstraints(false);
            content.addSubview(view);
        }
        let (tabs, c) = (&self.tabs, &content);
        for constraint in [
            tabs.topAnchor().constraintEqualToAnchor_constant(&c.topAnchor(), 14.0),
            buttons
                .topAnchor()
                .constraintEqualToAnchor_constant(&tabs.bottomAnchor(), 14.0),
            buttons
                .bottomAnchor()
                .constraintEqualToAnchor_constant(&c.bottomAnchor(), -18.0),
        ] {
            constraint.setActive(true);
        }
        for constraint in [
            tabs.leadingAnchor()
                .constraintEqualToAnchor_constant(&c.leadingAnchor(), 16.0),
            tabs.trailingAnchor()
                .constraintEqualToAnchor_constant(&c.trailingAnchor(), -16.0),
            buttons
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&c.trailingAnchor(), -18.0),
        ] {
            constraint.setActive(true);
        }
        *self.grid.borrow_mut() = Some(general);
        *self.desktop_grid.borrow_mut() = Some(desktop);

        // Found again by tag in wire().
        self.window.setInitialFirstResponder(Some(&self.host));
    }

    fn wire(self: &Rc<Self>, mtm: MainThreadMarker) {
        let run = |f: fn(&Rc<Self>)| {
            let weak = Rc::downgrade(self);
            move || {
                if let Some(this) = weak.upgrade() {
                    f(&this);
                }
            }
        };
        let content = self.window.contentView().expect("a window has a content view");
        // The first page's views are only in the window while it's shown.
        let page = self.tabs.tabViewItemAtIndex(0).view(mtm).expect("a page");
        for (root, tag, f) in [
            (&page, 1, Self::choose_picture as fn(&Rc<Self>)),
            (&page, 2, |this| {
                *this.picture.borrow_mut() = Some(PathBuf::new());
                this.update();
            }),
            (&content, 3, |this| this.close()),
        ] {
            let button = root.viewWithTag(tag).and_then(|v| v.downcast::<NSButton>().ok());
            ui::on_use(&button.expect("the button is there"), run(f));
        }
        ui::on_use(&self.save, run(Self::on_save));
        ui::on_use(&self.source.pick, run(|this| this.pick_item(false)));
        ui::on_use(&self.desktop.pick, run(|this| this.pick_item(true)));
        for control in [&self.source.choice, &self.desktop.choice, &self.mode, &self.size] {
            ui::on_use(control, run(Self::update));
        }
        ui::on_use(&self.password_only, run(Self::update));
        for (name, swatch) in &self.swatches {
            let name = *name;
            let weak = Rc::downgrade(self);
            ui::on_use(swatch, move || {
                if let Some(this) = weak.upgrade() {
                    *this.color.borrow_mut() = name.to_string();
                    this.update();
                }
            });
        }

        let delegate = Delegate::new(mtm, self.clone());
        let as_field: &ProtocolObject<dyn NSTextFieldDelegate> = ProtocolObject::from_ref(&*delegate);
        for field in [&self.host, &self.name] {
            unsafe { field.setDelegate(Some(as_field)) };
        }
        *self.delegate.borrow_mut() = Some(delegate);
    }

    /// Shows what goes with what's chosen.
    fn update(self: &Rc<Self>) {
        self.save.setEnabled(!value(&self.host).is_empty());

        let mut p = self.original.clone();
        p.name = self.wanted_name();
        p.color = self.color.borrow().clone();
        let picture = match &*self.picture.borrow() {
            None => p.avatar_path().and_then(|path| ui::open_image(&path)),
            Some(path) => ui::open_image(path),
        };
        self.remove.setEnabled(picture.is_some());
        self.face
            .setImage(Some(&avatar::draw(p.initials(), p.color_name(), picture, 64.0)));
        for (name, swatch) in &self.swatches {
            swatch.setImage(Some(&avatar::swatch(name, *name == p.color_name(), 24.0)));
        }

        if let Some(grid) = &*self.grid.borrow() {
            let manager = self.source.manager();
            grid.rowAtIndex(5).setHidden(manager.is_some());
            grid.rowAtIndex(6).setHidden(manager.is_none());
            self.set_example(&self.source);
        }
        if let Some(grid) = &*self.desktop_grid.borrow() {
            let (chosen, manager) = (self.desktop.chosen(), self.desktop.manager());
            let only = is_on(&self.password_only);
            grid.rowAtIndex(1).setHidden(chosen == 0);
            grid.rowAtIndex(2).setHidden(chosen == 0 || only);
            grid.rowAtIndex(3).setHidden(chosen != 1);
            grid.rowAtIndex(4).setHidden(manager.is_none());
            self.desktop_user
                .setPlaceholderString(Some(&ui::text(if manager.is_some() {
                    "If the item has none"
                } else {
                    ""
                })));
            self.set_example(&self.desktop);
        }
        self.in_tab.setEnabled(index(&self.mode) == 0);
        self.size.setEnabled(index(&self.mode) != 2);
        self.dynamic
            .setEnabled(index(&self.size) == 0 || index(&self.mode) == 2);
    }

    fn set_example(&self, source: &Source) {
        if let Some(manager) = source.manager() {
            source.item.setPlaceholderString(Some(&ui::text(manager.example())));
        }
    }

    fn wanted_name(&self) -> String {
        match value(&self.name) {
            name if name.is_empty() => value(&self.host),
            name => name,
        }
    }

    fn typed(self: &Rc<Self>, field: &NSTextField) {
        if std::ptr::eq(field, &*self.name) {
            self.names_itself.set(false);
        } else if self.names_itself.get() {
            self.name.setStringValue(&self.host.stringValue());
        }
        self.update();
    }

    fn choose_picture(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        ui::choose_files(
            &self.window,
            "Choose a picture for this connection.",
            &[ui::picture_type()],
            false,
            move |paths| {
                if let (Some(this), Some(path)) = (weak.upgrade(), paths.into_iter().next()) {
                    *this.picture.borrow_mut() = Some(path);
                    this.update();
                }
            },
        );
    }

    /// Lists the password manager's items to choose from.
    fn pick_item(self: &Rc<Self>, desktop: bool) {
        let source = if desktop { &self.desktop } else { &self.source };
        let Some(manager) = source.manager() else { return };
        source.pick.setEnabled(false);
        let weak = super::MainOnly::new(Rc::downgrade(self));
        // It may wait for the user to unlock it.
        std::thread::spawn(move || {
            let found = managers::list_items(manager);
            super::on_main(move || {
                let weak: Weak<Self> = weak.take();
                if let Some(this) = weak.upgrade() {
                    this.offer_items(desktop, found);
                }
            });
        });
    }

    fn offer_items(self: &Rc<Self>, desktop: bool, found: Result<Vec<managers::VaultItem>, String>) {
        let mtm = self.window.mtm();
        let source = if desktop { &self.desktop } else { &self.source };
        source.pick.setEnabled(true);
        let items = match found {
            Ok(items) if items.is_empty() => {
                return ui::tell(
                    mtm,
                    Some(&self.window),
                    "No Items Found",
                    "There are no logins to choose from.",
                );
            }
            Ok(items) => items,
            Err(e) if managers::needs_proton_sign_in(&e) => {
                let weak = Rc::downgrade(self);
                return proton::sign_in(&self.window, move |ok| {
                    if let Some(this) = weak.upgrade().filter(|_| ok) {
                        this.pick_item(desktop);
                    }
                });
            }
            Err(e) => return ui::tell(mtm, Some(&self.window), "Couldn’t List the Items", &e),
        };
        let menu = objc2_app_kit::NSMenu::new(mtm);
        let mut vault = String::new();
        for item in items {
            if item.vault != vault {
                vault.clone_from(&item.vault);
                ui::menu_item(&menu, &vault, None);
            }
            let weak = Rc::downgrade(self);
            let run = Box::new(move || {
                if let Some(this) = weak.upgrade() {
                    let source = if desktop { &this.desktop } else { &this.source };
                    source.item.setStringValue(&ui::text(&item.reference));
                }
            });
            ui::menu_item(&menu, &item.title, Some(run)).setIndentationLevel(1);
        }
        menu.popUpMenuPositioningItem_atLocation_inView(None, objc2_foundation::NSPoint::ZERO, Some(&source.pick));
    }

    /// What was entered, or the page where something's wrong and what.
    fn result(&self) -> Result<(Profile, Passwords), (isize, String)> {
        let mut p = self.original.clone();
        p.host = value(&self.host);
        p.name = self.wanted_name();
        p.set_user(&value(&self.user));
        p.color = self.color.borrow().clone();
        p.screen = [ScreenMode::Window, ScreenMode::Fullscreen, ScreenMode::AllMonitors][index(&self.mode).min(2)];
        p.separate_window = !is_on(&self.in_tab);
        p.size = self.sizes.get(index(&self.size)).copied().flatten();
        if p.screen == ScreenMode::AllMonitors {
            // It has to have the displays' sizes.
            p.size = None;
        }
        p.dynamic_resolution = is_on(&self.dynamic);
        p.color_depth = [32, 24, 16][index(&self.depth).min(2)];
        p.audio = [Audio::Local, Audio::Remote, Audio::Off][index(&self.audio).min(2)];
        p.clipboard = is_on(&self.clipboard);
        p.share_home = is_on(&self.home);
        p.microphone = is_on(&self.microphone);
        p.printers = is_on(&self.printers);
        p.network = [Network::Auto, Network::Lan, Network::Broadband, Network::Modem][index(&self.network).min(3)];
        p.gateway = value(&self.gateway);
        p.certificates =
            [CertPolicy::Ask, CertPolicy::TrustFirstUse, CertPolicy::Ignore][index(&self.certificates).min(2)];
        p.extra_args = value(&self.extra);
        p.ssh_keys = is_on(&self.ssh_keys);
        p.ssh_host = value(&self.ssh_host);
        p.ssh_user = value(&self.ssh_user);
        crate::args::build(&p, (800, 600, 100)).map_err(|e| (3, e))?;

        p.password_ref = match self.source.manager() {
            Some(m) => self.source.reference(m).map_err(|e| (0, e))?,
            None => String::new(),
        };
        p.desktop_login = match (self.desktop.manager(), self.desktop.chosen()) {
            (Some(m), _) => DesktopLogin::Manager(self.desktop.reference(m).map_err(|e| (0, e))?),
            (None, 1) => DesktopLogin::Own,
            _ => DesktopLogin::None,
        };
        let any = p.desktop_login != DesktopLogin::None;
        p.desktop_user = if any { value(&self.desktop_user) } else { String::new() };
        p.desktop_password_only = any && is_on(&self.password_only);
        // Last, since it writes a file.
        match &*self.picture.borrow() {
            None => {}
            Some(path) if path.as_os_str().is_empty() => p.avatar.clear(),
            Some(path) => p.avatar = avatar::store(path).map_err(|e| (0, e))?,
        }
        // As typed: a password may end in a space.
        let typed = |field: &NSSecureTextField, wanted: bool| match wanted {
            true => field.stringValue().to_string(),
            false => String::new(),
        };
        let passwords = Passwords {
            sign_in: typed(&self.password, p.password_ref.is_empty()),
            desktop: typed(&self.desktop_password, p.desktop_login == DesktopLogin::Own),
        };
        Ok((p, passwords))
    }

    fn on_save(self: &Rc<Self>) {
        let saved = self.result().and_then(|(p, passwords)| {
            let new_picture = (p.avatar != self.original.avatar).then(|| p.avatar.clone());
            (self.on_save)(p, passwords).map_err(|e| {
                if let Some(file) = new_picture {
                    profile::remove_avatar_if_unused(&file, &[]);
                }
                (0, e)
            })
        });
        match saved {
            Ok(()) => self.close(),
            Err((page, message)) => {
                self.tabs.selectTabViewItemAtIndex(page);
                ui::tell(
                    self.window.mtm(),
                    Some(&self.window),
                    "Couldn’t Save the Connection",
                    &message,
                );
            }
        }
    }

    fn close(self: &Rc<Self>) {
        self.password.setStringValue(ns_string!(""));
        self.desktop_password.setStringValue(ns_string!(""));
        self.parent.endSheet(&self.window);
        self.window.orderOut(None);
        // Break the circle, once the button that got us here is done with.
        let delegate = super::MainOnly::new(self.delegate.take());
        super::on_main(move || drop(delegate.take()));
    }
}

define_class!(
    /// Follows what's typed, and keeps the editor while it's open.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPEditorDelegate"]
    #[ivars = Rc<Editor>]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSControlTextEditingDelegate for Delegate {
        #[unsafe(method(controlTextDidChange:))]
        fn did_change(&self, notification: &NSNotification) {
            let field = notification.object().and_then(|o| o.downcast::<NSTextField>().ok());
            if let Some(field) = field {
                self.ivars().typed(&field);
            }
        }
    }

    unsafe impl NSTextFieldDelegate for Delegate {}
);

impl Delegate {
    fn new(mtm: MainThreadMarker, editor: Rc<Editor>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(editor);
        unsafe { msg_send![super(this), init] }
    }
}
