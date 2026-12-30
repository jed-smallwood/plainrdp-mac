//! The main window: saved connections in a sidebar, and the Overview.

use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSBezelStyle, NSColor, NSControlTextEditingDelegate, NSEvent, NSFont, NSImage, NSMenu,
    NSMenuDelegate, NSModalResponseOK, NSSavePanel, NSScrollView, NSSplitViewController, NSSplitViewItem,
    NSTableCellView, NSTableColumn, NSTableView, NSTableViewDataSource, NSTableViewDelegate, NSTableViewStyle,
    NSTextField, NSToolbar, NSToolbarDelegate, NSToolbarDisplayMode, NSToolbarFlexibleSpaceItemIdentifier,
    NSToolbarItem, NSToolbarItemIdentifier, NSToolbarSidebarTrackingSeparatorItemIdentifier,
    NSToolbarToggleSidebarItemIdentifier, NSView, NSViewController, NSWindow, NSWindowDelegate, NSWindowStyleMask,
    NSWindowTabbingMode, NSWindowToolbarStyle,
};
use objc2_foundation::{NSArray, NSIndexSet, NSInteger, NSNotification, NSObject, NSSize, NSString, ns_string};

use super::overview::Overview;
use super::window::{self, State};
use super::{avatar, editor, keychain, new_window, on_main, ui};
use crate::profile::{self, DesktopLogin, Profile};

const ADD: &str = "add";
const QUICK: &str = "quick";

thread_local! {
    static LIBRARY: OnceCell<Rc<Library>> = const { OnceCell::new() };
}

pub struct Library {
    pub window: Retained<NSWindow>,
    table: Retained<Table>,
    quick: Retained<NSTextField>,
    overview: Rc<Overview>,
    /// None of what uses it keeps it.
    _controller: Retained<Controller>,
    profiles: RefCell<Vec<Profile>>,
    /// A change is waiting to be shown.
    stale: Cell<bool>,
}

pub fn get(mtm: MainThreadMarker) -> Rc<Library> {
    LIBRARY.with(|l| l.get_or_init(|| Library::new(mtm)).clone())
}

/// If it's been opened.
fn existing() -> Option<Rc<Library>> {
    LIBRARY.with(|l| l.get().cloned())
}

/// Sessions came, went or changed. Shown once this is over.
pub fn sessions_changed() {
    let Some(library) = existing() else { return };
    if !library.stale.replace(true) {
        on_main(|| {
            if let Some(library) = existing() {
                library.stale.set(false);
                library.reload_table();
                library.overview.reload();
            }
        });
    }
}

/// A connection's file was changed elsewhere in the app.
pub fn connections_changed() {
    if let Some(library) = existing() {
        library.reload(None);
    }
}

pub fn fill_background_menu(menu: &NSMenu) {
    if let Some(library) = existing() {
        library.overview.fill_menu(menu, &library.window);
    }
}

/// The connection that a name or address means: a saved one, or a new one.
pub fn find(name: &str) -> Profile {
    let same = |a: &str| a.eq_ignore_ascii_case(name);
    let saved = profile::load_all().into_iter().find(|p| same(&p.name) || same(&p.host));
    saved.unwrap_or_else(|| Profile::new_for_host(name))
}

impl Library {
    fn new(mtm: MainThreadMarker) -> Rc<Self> {
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView;
        let window = new_window(mtm, NSSize::new(980.0, 640.0), style);
        window.setTitle(ns_string!("PlainRDP"));
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        let controller = Controller::new(mtm);

        let table = Table::new(mtm);
        table.setStyle(NSTableViewStyle::SourceList);
        table.setHeaderView(None);
        table.setRowHeight(44.0);
        let column = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("connection"));
        table.addTableColumn(&column);
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(&*controller)));
            table.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
            table.setTarget(Some(&controller));
            table.setDoubleAction(Some(sel!(connectRow:)));
        }
        let menu = NSMenu::new(mtm);
        menu.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        unsafe { table.setMenu(Some(&menu)) };
        table.setAccessibilityLabel(Some(ns_string!("Connections")));
        let scroller = NSScrollView::new(mtm);
        scroller.setDrawsBackground(false);
        scroller.setHasVerticalScroller(true);
        scroller.setAutohidesScrollers(true);
        scroller.setDocumentView(Some(&table));

        let overview = Overview::new(mtm);
        let split = NSSplitViewController::new(mtm);
        let page = |view: &NSView| {
            let page = NSViewController::new(mtm);
            page.setView(view);
            page
        };
        let sidebar = NSSplitViewItem::sidebarWithViewController(&page(&scroller));
        sidebar.setMinimumThickness(200.0);
        sidebar.setMaximumThickness(360.0);
        split.addSplitViewItem(&sidebar);
        let content = NSSplitViewItem::splitViewItemWithViewController(&page(&overview.view));
        content.setMinimumThickness(320.0);
        split.addSplitViewItem(&content);

        let quick = NSTextField::textFieldWithString(ns_string!(""), mtm);
        quick.setPlaceholderString(Some(ns_string!("Connect to a name or address")));
        quick.setBezelStyle(objc2_app_kit::NSTextFieldBezelStyle::RoundedBezel);
        ui::size(&quick, Some(260.0), None);
        ui::on_use(&quick, || {
            if let Some(library) = existing() {
                library.quick_connect();
            }
        });
        // Only on Return, not when it loses the focus.
        if let Some(cell) = quick.cell() {
            cell.setSendsActionOnEndEditing(false);
        }

        let this = Rc::new(Self {
            window,
            table,
            quick,
            overview,
            _controller: controller.clone(),
            profiles: RefCell::new(profile::load_all()),
            stale: Cell::new(false),
        });
        let _ = controller.ivars().set(this.clone());

        let window = &this.window;
        window.setContentViewController(Some(&split));
        window.setContentSize(NSSize::new(980.0, 640.0));
        window.setContentMinSize(NSSize::new(560.0, 320.0));
        let toolbar = NSToolbar::initWithIdentifier(NSToolbar::alloc(mtm), ns_string!("library"));
        toolbar.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        toolbar.setDisplayMode(NSToolbarDisplayMode::IconOnly);
        window.setToolbar(Some(&toolbar));
        window.setToolbarStyle(NSWindowToolbarStyle::Unified);
        window.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        window.center();
        window.setFrameAutosaveName(ns_string!("library"));
        this.table.reloadData();
        this.overview.reload();
        this
    }

    pub fn show(&self) {
        self.window.makeKeyAndOrderFront(None);
        sessions_changed();
    }

    pub fn focus_quick_connect(&self) {
        self.show();
        self.window.makeFirstResponder(Some(&self.quick));
    }

    fn quick_connect(&self) {
        let host = self.quick.stringValue().to_string().trim().to_string();
        if !host.is_empty() {
            self.quick.setStringValue(ns_string!(""));
            window::open(self.window.mtm(), &find(&host));
        }
    }

    /// Reads the connections again, keeping the one selected.
    fn reload(&self, select: Option<&str>) {
        let selected = select.map(str::to_string).or_else(|| self.selected().map(|p| p.id));
        *self.profiles.borrow_mut() = profile::load_all();
        self.table.reloadData();
        let row = self
            .profiles
            .borrow()
            .iter()
            .position(|p| Some(&p.id) == selected.as_ref());
        if let Some(row) = row {
            let rows = NSIndexSet::indexSetWithIndex(row);
            self.table.selectRowIndexes_byExtendingSelection(&rows, false);
            self.table.scrollRowToVisible(row as isize);
        }
        self.overview.reload();
    }

    fn reload_table(&self) {
        let row = self.table.selectedRow();
        self.table.reloadData();
        if row >= 0 {
            let rows = NSIndexSet::indexSetWithIndex(row as usize);
            self.table.selectRowIndexes_byExtendingSelection(&rows, false);
        }
    }

    fn at(&self, row: NSInteger) -> Option<Profile> {
        self.profiles.borrow().get(usize::try_from(row).ok()?).cloned()
    }

    fn selected(&self) -> Option<Profile> {
        self.at(self.table.selectedRow())
    }

    pub fn has_selection(&self) -> bool {
        self.window.isKeyWindow() && self.selected().is_some()
    }

    /// Runs something with the connection selected, for the File menu.
    pub fn with_selected(self: &Rc<Self>, run: impl Fn(&Rc<Self>, Profile)) {
        if let Some(p) = self.selected() {
            run(self, p);
        }
    }

    fn row(&self, mtm: MainThreadMarker, p: &Profile) -> Retained<NSView> {
        let face = ui::image_view(mtm, &avatar::of(p, 28.0), 28.0);
        let name = ui::label(mtm, &p.name);
        let host = ui::label(mtm, &p.host);
        host.setFont(Some(&NSFont::systemFontOfSize(NSFont::smallSystemFontSize())));
        host.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let words = if p.name == p.host {
            ui::stack(mtm, true, 1.0, &[&name])
        } else {
            ui::stack(mtm, true, 1.0, &[&name, &host])
        };
        let color = window::of(&p.key()).map(|s| match s.state() {
            State::Connected => (NSColor::systemGreenColor(), "Connected"),
            State::Connecting => (NSColor::systemYellowColor(), "Connecting"),
            State::Ended(_) => (NSColor::systemRedColor(), "Disconnected"),
        });
        let mut views: Vec<&NSView> = vec![&face, &words];
        let dot = color.map(|(color, state)| {
            let dot = ui::image_view(mtm, &avatar::dot(&color, 8.0), 8.0);
            dot.setToolTip(Some(&ui::text(state)));
            dot
        });
        if let Some(dot) = &dot {
            views.push(dot);
        }
        let stack = ui::stack(mtm, false, 9.0, &views);
        // The words take the room there is, which puts the dot at the end.
        words.setContentHuggingPriority_forOrientation(1.0, objc2_app_kit::NSLayoutConstraintOrientation::Horizontal);
        for label in [&name, &host] {
            label.setContentCompressionResistancePriority_forOrientation(
                1.0,
                objc2_app_kit::NSLayoutConstraintOrientation::Horizontal,
            );
        }
        let cell = NSTableCellView::new(mtm);
        ui::fill(&cell, &stack, (2.0, 0.0));
        cell.into_super()
    }

    fn fill_row_menu(self: &Rc<Self>, menu: &NSMenu) {
        let Some(p) = self.at(self.table.clickedRow()) else {
            ui::menu_item(menu, "New Connection…", Some(self.doing(|this| this.new_connection())));
            ui::menu_item(menu, "Import…", Some(self.doing(|this| this.import())));
            return;
        };
        let with = |run: fn(&Rc<Self>, Profile)| -> Option<Box<dyn Fn()>> {
            let (this, p) = (self.clone(), p.clone());
            Some(Box::new(move || run(&this, p.clone())))
        };
        let line = || menu.addItem(&objc2_app_kit::NSMenuItem::separatorItem(menu.mtm()));
        let session = window::of(&p.key());
        let title = if session.is_some() { "Show" } else { "Connect" };
        ui::menu_item(menu, title, with(|this, p| window::open(this.window.mtm(), &p)));
        if let Some(session) = session {
            ui::menu_item(menu, "Disconnect", Some(Box::new(move || session.close())));
        }
        line();
        ui::menu_item(menu, "Edit…", with(Self::edit));
        ui::menu_item(menu, "Duplicate", with(Self::duplicate));
        ui::menu_item(menu, "Export…", with(Self::export));
        ui::menu_item(menu, "Show Log", with(|this, p| this.show_log(&p)));
        line();
        ui::menu_item(menu, "Delete…", with(Self::delete));
    }

    fn doing(self: &Rc<Self>, run: fn(&Rc<Self>)) -> Box<dyn Fn()> {
        let this = self.clone();
        Box::new(move || run(&this))
    }

    fn tell(&self, title: &str, message: &str) {
        ui::tell(self.window.mtm(), Some(&self.window), title, message);
    }

    fn show_log(&self, p: &Profile) {
        if !window::show_log(&p.name) {
            self.tell("There’s No Log Yet", &format!("“{}” hasn’t been connected to.", p.name));
        }
    }

    // -- Changing connections --------------------------------------------------

    pub fn new_connection(self: &Rc<Self>) {
        self.show();
        self.edit(Profile::default());
    }

    /// Edits a connection, or saves a new one.
    pub fn edit(self: &Rc<Self>, p: Profile) {
        if self.window.attachedSheet().is_some() {
            return;
        }
        let this = self.clone();
        let before = p.clone();
        let title = if p.path.is_some() {
            "Edit Connection"
        } else {
            "New Connection"
        };
        editor::open(&self.window, &p, title, move |mut p, passwords| {
            profile::save(&mut p).map_err(|e| format!("Its file couldn’t be written: {e}."))?;
            let all = profile::load_all();
            if !before.same_account(&p) {
                keychain::forget_unless_used(&before, &all);
            }
            let kept = if passwords.sign_in.is_empty() {
                let others: Vec<Profile> = all.iter().filter(|o| o.path != p.path).cloned().collect();
                keychain::forget_unless_used(&p, &others);
                Ok(())
            } else {
                keychain::set_password(&p, &passwords.sign_in)
            };
            let kept = kept.and(keychain::set_desktop_password(&p.id, &passwords.desktop));
            if before.avatar != p.avatar && !before.avatar.is_empty() {
                profile::remove_avatar_if_unused(&before.avatar, &all);
            }
            window::saved(&before.key(), &p);
            this.reload(Some(&p.id));
            // The connection is saved, so this isn't a reason to refuse.
            if let Err(e) = kept {
                let this = this.clone();
                let this = super::MainOnly::new(this);
                on_main(move || {
                    this.take()
                        .tell("The Password Wasn’t Saved", &format!("The keychain said: {e}"))
                });
            }
            Ok(())
        });
    }

    fn duplicate(self: &Rc<Self>, p: Profile) {
        let mut copy = p.clone();
        copy.path = None;
        copy.id.clear();
        copy.name = format!("{} copy", p.name);
        // With a picture of its own, so that deleting one keeps the other's.
        if let Some(path) = p.avatar_path() {
            copy.avatar = avatar::store(&path).unwrap_or_default();
        }
        if let Err(e) = profile::save(&mut copy) {
            return self.tell("Couldn’t Duplicate the Connection", &e.to_string());
        }
        if let Some(password) = keychain::desktop_password(&p.id)
            && let Err(e) = keychain::set_desktop_password(&copy.id, &password)
        {
            eprintln!("plainrdp: the copy has no desktop password: {e}");
        }
        self.reload(Some(&copy.id));
    }

    pub fn delete(self: &Rc<Self>, p: Profile) {
        let this = self.clone();
        ui::confirm(
            &self.window,
            &format!("Delete “{}”?", p.name),
            "The connection and its saved passwords will be deleted. The computer isn’t affected.",
            "Delete",
            move || {
                if let Err(e) = profile::delete(&p) {
                    // The sheet that asked is still going away.
                    let (this, e) = (super::MainOnly::new(this.clone()), e.to_string());
                    return on_main(move || this.take().tell("Couldn’t Delete the Connection", &e));
                }
                if let Some(session) = window::of(&p.key()) {
                    session.close();
                }
                let left = profile::load_all();
                keychain::forget_unless_used(&p, &left);
                let _ = keychain::set_desktop_password(&p.id, "");
                let _ = keychain::set_ssh_password(&p.id, "", "");
                if !p.avatar.is_empty() {
                    profile::remove_avatar_if_unused(&p.avatar, &left);
                }
                this.reload(None);
            },
        );
    }

    pub fn import(self: &Rc<Self>) {
        self.show();
        let this = self.clone();
        let message = "Choose Remote Desktop files to add as connections.";
        ui::choose_files(&self.window, message, &[ui::rdp_type()], true, move |paths| {
            this.import_files(&paths);
        });
    }

    pub fn import_files(self: &Rc<Self>, paths: &[PathBuf]) {
        let (mut problems, mut reset, mut last) = (Vec::new(), Vec::new(), None);
        for path in paths {
            match import_file(path) {
                Ok((id, turned_off)) => {
                    last = Some(id);
                    for what in turned_off {
                        if !reset.contains(&what) {
                            reset.push(what);
                        }
                    }
                }
                Err(e) => problems.push(format!("{}: {e}", path.display())),
            }
        }
        self.reload(last.as_deref());
        if !problems.is_empty() {
            self.tell("Couldn’t Import Everything", &problems.join("\n"));
        } else if !reset.is_empty() {
            self.tell(
                "Some Settings Were Left Out",
                &format!(
                    "A file from someone else could use them to do harm: {}. If you trust it, set them in Edit Connection.",
                    reset.join(", ")
                ),
            );
        }
    }

    pub fn export(self: &Rc<Self>, p: Profile) {
        let panel = NSSavePanel::savePanel(self.window.mtm());
        panel.setNameFieldStringValue(&ui::text(&format!("{}.rdp", p.name.replace(['/', ':'], "-"))));
        panel.setAllowedContentTypes(&NSArray::from_retained_slice(&[ui::rdp_type()]));
        let (this, chosen) = (self.clone(), panel.clone());
        let done = RcBlock::new(move |answer| {
            let path = chosen.URL().and_then(|url| url.path());
            let Some(path) = path.filter(|_| answer == NSModalResponseOK) else {
                return;
            };
            // What only means something here stays here.
            let copy = Profile {
                id: String::new(),
                avatar: String::new(),
                desktop_login: DesktopLogin::None,
                desktop_user: String::new(),
                desktop_password_only: false,
                ..p.clone()
            };
            if let Err(e) = profile::write_file(&copy, Path::new(&path.to_string())) {
                let (this, e) = (super::MainOnly::new(this.clone()), e.to_string());
                on_main(move || this.take().tell("Couldn’t Export the Connection", &e));
            }
        });
        panel.beginSheetModalForWindow_completionHandler(&self.window, &done);
    }
}

fn import_file(path: &Path) -> std::io::Result<(String, Vec<&'static str>)> {
    let (mut p, reset) = profile::import_file(path)?;
    if p.host.is_empty() {
        return Err(std::io::Error::other("it doesn’t name a computer"));
    }
    // From elsewhere, these could be another connection's.
    p.avatar.clear();
    p.id.clear();
    profile::save(&mut p)?;
    Ok((p.id, reset))
}

define_class!(
    /// The sidebar's list. Return connects, and Delete deletes.
    #[unsafe(super(NSTableView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPTable"]
    struct Table;

    unsafe impl NSObjectProtocol for Table {}

    impl Table {
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            const RETURN: u16 = 0x24;
            const ENTER: u16 = 0x4C;
            const DELETE: u16 = 0x33;
            let library = existing().filter(|l| l.selected().is_some());
            match (event.keyCode(), library) {
                (RETURN | ENTER, Some(l)) => l.with_selected(|l, p| window::open(l.window.mtm(), &p)),
                (DELETE, Some(l)) => l.with_selected(Library::delete),
                _ => unsafe { msg_send![super(self), keyDown: event] },
            }
        }
    }
);

impl Table {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPLibraryController"]
    #[ivars = OnceCell<Rc<Library>>]
    struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    unsafe impl NSControlTextEditingDelegate for Controller {}

    unsafe impl NSTableViewDataSource for Controller {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _: &NSTableView) -> NSInteger {
            self.ivars().get().map_or(0, |l| l.profiles.borrow().len() as NSInteger)
        }
    }

    unsafe impl NSTableViewDelegate for Controller {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(&self, _: &NSTableView, _: Option<&NSTableColumn>, row: NSInteger) -> Option<Retained<NSView>> {
            self.row_view(row)
        }

        /// Type a name to go to it.
        #[unsafe(method_id(tableView:typeSelectStringForTableColumn:row:))]
        fn type_select(&self, _: &NSTableView, _: Option<&NSTableColumn>, row: NSInteger) -> Option<Retained<NSString>> {
            self.row_name(row)
        }
    }

    unsafe impl NSMenuDelegate for Controller {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            menu.removeAllItems();
            if let Some(library) = self.ivars().get() {
                library.fill_row_menu(menu);
            }
        }
    }

    unsafe impl NSToolbarDelegate for Controller {
        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn default_items(&self, _: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
            toolbar_items()
        }

        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn allowed_items(&self, _: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
            toolbar_items()
        }

        #[unsafe(method_id(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn toolbar_item(&self, _: &NSToolbar, id: &NSToolbarItemIdentifier, _: bool) -> Option<Retained<NSToolbarItem>> {
            self.make_item(id)
        }
    }

    unsafe impl NSWindowDelegate for Controller {
        /// The pictures stop while nobody can see them.
        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn did_change_occlusion_state(&self, _: &NSNotification) {
            sessions_changed();
        }
    }

    impl Controller {
        #[unsafe(method(connectRow:))]
        fn connect_row(&self, _: Option<&AnyObject>) {
            let Some(library) = self.ivars().get() else { return };
            if let Some(p) = library.at(library.table.clickedRow()) {
                window::open(self.mtm(), &p);
            }
        }
    }
);

impl Controller {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(OnceCell::new());
        unsafe { msg_send![super(this), init] }
    }

    fn row_view(&self, row: NSInteger) -> Option<Retained<NSView>> {
        let library = self.ivars().get()?;
        Some(library.row(self.mtm(), &library.at(row)?))
    }

    fn row_name(&self, row: NSInteger) -> Option<Retained<NSString>> {
        Some(ui::text(&self.ivars().get()?.at(row)?.name))
    }

    fn make_item(&self, id: &NSToolbarItemIdentifier) -> Option<Retained<NSToolbarItem>> {
        let item = NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(self.mtm()), id);
        match id.to_string().as_str() {
            ADD => {
                let plus = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    ns_string!("plus"),
                    Some(ns_string!("New Connection")),
                )?;
                let button =
                    unsafe { objc2_app_kit::NSButton::buttonWithImage_target_action(&plus, None, None, self.mtm()) };
                button.setBezelStyle(NSBezelStyle::Toolbar);
                ui::on_use(&button, || {
                    if let Some(library) = existing() {
                        library.new_connection();
                    }
                });
                item.setView(Some(&button));
                item.setLabel(ns_string!("New Connection"));
                item.setToolTip(Some(ns_string!("New connection")));
            }
            QUICK => {
                item.setView(Some(&self.ivars().get()?.quick));
                item.setLabel(ns_string!("Connect"));
            }
            _ => return None,
        }
        Some(item)
    }
}

fn toolbar_items() -> Retained<NSArray<NSToolbarItemIdentifier>> {
    unsafe {
        NSArray::from_slice(&[
            NSToolbarToggleSidebarItemIdentifier,
            NSToolbarFlexibleSpaceItemIdentifier,
            ns_string!(ADD),
            NSToolbarSidebarTrackingSeparatorItemIdentifier,
            NSToolbarFlexibleSpaceItemIdentifier,
            ns_string!(QUICK),
        ])
    }
}
