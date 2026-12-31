//! The main window: saved connections in a sidebar, the sessions' tabs in the title
//! bar, and below them the Overview, a session, or a connection's page.

use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSBezelStyle, NSButton, NSButtonType, NSCellImagePosition, NSColor, NSControlSize,
    NSControlStateValueOff, NSControlStateValueOn, NSControlTextEditingDelegate, NSEvent, NSFont, NSFontWeightSemibold,
    NSImage, NSLayoutAttribute, NSLayoutConstraintOrientation, NSMenu, NSMenuDelegate, NSModalResponseOK, NSSavePanel,
    NSScrollView, NSSearchField, NSSearchFieldCell, NSSplitViewController, NSSplitViewItem, NSTableCellView,
    NSTableColumn, NSTableView, NSTableViewDataSource, NSTableViewDelegate, NSTableViewStyle, NSToolbar,
    NSToolbarDelegate, NSToolbarDisplayMode, NSToolbarItem, NSToolbarItemIdentifier,
    NSToolbarSidebarTrackingSeparatorItemIdentifier, NSToolbarToggleSidebarItemIdentifier, NSView, NSViewController,
    NSWindow, NSWindowDelegate, NSWindowStyleMask, NSWindowTitleVisibility, NSWindowToolbarStyle,
};
use objc2_foundation::{
    NSArray, NSIndexSet, NSInteger, NSNotification, NSObject, NSPoint, NSSize, NSString, ns_string,
};

use super::overview::Overview;
use super::page::{Choice, Page};
use super::tabs::{self, Look, Strip};
use super::window::{self, Session, State};
use super::{avatar, editor, keychain, new_window, on_main, ui};
use crate::profile::{self, DesktopLogin, Profile};

const OVERVIEW: &str = "overview";
const TABS: &str = "tabs";

/// The sidebar with only avatars. Wide enough for the window's three buttons.
const RAIL: f64 = 80.0;

thread_local! {
    static LIBRARY: OnceCell<Rc<Library>> = const { OnceCell::new() };
}

/// What's under the tabs.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Shown {
    Overview,
    Session(u32),
    /// A connection without a tab, by its key.
    Page(String),
}

pub struct Library {
    pub window: Retained<NSWindow>,
    sidebar: Retained<NSSplitViewItem>,
    table: Retained<Table>,
    quick: Retained<NSSearchField>,
    /// What the full sidebar has, and the one with only avatars.
    wide: Vec<Retained<NSView>>,
    narrow: Vec<Retained<NSView>>,
    hint: Retained<NSView>,
    chevron: Retained<NSButton>,
    compact: Cell<bool>,
    strip: Retained<Strip>,
    overview_button: Retained<NSButton>,
    stage: Retained<NSView>,
    overview: Rc<Overview>,
    page: Page,
    /// The sessions in tabs, in order.
    tabs: RefCell<Vec<u32>>,
    shown: RefCell<Shown>,
    /// The sidebar's choice is following what's shown, not the user.
    following: Cell<bool>,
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
                library.refresh();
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

/// Whether a session's tab is the one chosen.
pub fn shows(id: u32) -> bool {
    existing().is_some_and(|l| *l.shown.borrow() == Shown::Session(id))
}

// The tabs' side of it.

pub fn choose_tab(id: u32) {
    if let Some(library) = existing().filter(|l| !shows(id) && l.tabs.borrow().contains(&id)) {
        library.go(Shown::Session(id));
    }
}

pub fn close_tab(id: u32) {
    // After the click, which is in the tab.
    on_main(move || {
        if let Some(session) = window::find(id) {
            session.close();
        }
    });
}

pub fn move_tab(id: u32, to: usize) {
    let Some(library) = existing() else { return };
    let moved = {
        let mut tabs = library.tabs.borrow_mut();
        match tabs.iter().position(|t| *t == id) {
            Some(from) if from != to && to < tabs.len() => {
                let tab = tabs.remove(from);
                tabs.insert(to, tab);
                true
            }
            _ => false,
        }
    };
    if moved {
        library.fill_tabs();
    }
}

pub fn pull_out(id: u32, at: NSPoint) {
    // After the drag, which is in the tab.
    on_main(move || {
        if let Some(session) = window::find(id).filter(|s| s.is_in_tab()) {
            session.move_to_window(Some(at), false, true);
        }
    });
}

pub fn tab_menu(mtm: MainThreadMarker, id: u32) -> Option<Retained<NSMenu>> {
    let session = window::find(id)?;
    let menu = NSMenu::new(mtm);
    let with = |run: fn(&Rc<Session>)| -> Option<Box<dyn Fn()>> {
        Some(Box::new(move || {
            if let Some(session) = window::find(id) {
                run(&session);
            }
        }))
    };
    let line = || menu.addItem(&objc2_app_kit::NSMenuItem::separatorItem(mtm));
    let can_type = session.is_connected() && session.has_desktop_login();
    ui::menu_item(
        &menu,
        "Reconnect",
        with(|s| {
            s.show();
            s.reconnect();
        }),
    );
    let login = with(|s| s.type_desktop_login()).filter(|_| can_type);
    ui::menu_item(&menu, "Type Desktop Login", login);
    line();
    ui::menu_item(
        &menu,
        "Move to New Window",
        with(|s| s.move_to_window(None, false, true)),
    );
    ui::menu_item(
        &menu,
        "Show Log",
        with(|s| {
            window::show_log(&s.name());
        }),
    );
    line();
    ui::menu_item(&menu, "Close Tab", with(|s| s.close()));
    Some(menu)
}

/// Remembers that the sidebar shows only avatars.
fn compact_file() -> PathBuf {
    profile::data_dir().join("compact-sidebar")
}

fn symbol(name: &str, says: &str) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&ui::text(name), Some(&ui::text(says)))
}

/// A button that's only a symbol.
fn icon_button(mtm: MainThreadMarker, name: &str, says: &str, run: fn(&Rc<Library>)) -> Retained<NSButton> {
    let button = ui::button(mtm, "", move || {
        if let Some(library) = existing() {
            run(&library);
        }
    });
    button.setImage(symbol(name, says).as_deref());
    button.setImagePosition(NSCellImagePosition::ImageOnly);
    button.setBezelStyle(NSBezelStyle::AccessoryBarAction);
    button.setBordered(false);
    button.setToolTip(Some(&ui::text(says)));
    ui::size(&button, Some(24.0), Some(24.0));
    button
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
        let window = new_window(mtm, NSSize::new(1200.0, 780.0), style);
        window.setTitle(ns_string!("PlainRDP"));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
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
            // As in the Linux app, a click is enough.
            table.setAction(Some(sel!(connectRow:)));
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

        let quick = NSSearchField::new(mtm);
        quick.setPlaceholderString(Some(ns_string!("Quick Connect")));
        quick.setToolTip(Some(ns_string!("Type a computer’s name or address and press Return")));
        quick.setControlSize(NSControlSize::Large);
        // Only on Return, not while typing.
        quick.setSendsWholeSearchString(true);
        quick.setSendsSearchStringImmediately(false);
        if let Some(cell) = quick.cell().and_then(|c| c.downcast::<NSSearchFieldCell>().ok())
            && let Some(button) = cell.searchButtonCell()
        {
            button.setImage(symbol("desktopcomputer", "Computer").as_deref());
        }
        ui::on_use(&quick, || {
            if let Some(library) = existing() {
                library.quick_connect();
            }
        });

        // -- The sidebar -------------------------------------------------------

        let heading = ui::label(mtm, "Connections");
        let font = unsafe { NSFont::systemFontOfSize_weight(NSFont::smallSystemFontSize(), NSFontWeightSemibold) };
        heading.setFont(Some(&font));
        heading.setTextColor(Some(&NSColor::secondaryLabelColor()));
        heading.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
        let add = icon_button(mtm, "plus", "New Connection", |l| l.new_connection());
        let heading = ui::stack(mtm, false, 4.0, &[&heading, &add]);
        let add_narrow = icon_button(mtm, "plus", "New Connection", |l| l.new_connection());
        let add_narrow = ui::stack(mtm, true, 0.0, &[&add_narrow]);
        add_narrow.setAlignment(NSLayoutAttribute::CenterX);
        let hint = ui::note(mtm, "No saved connections yet. Click + to add one.", 180.0);
        let chevron = icon_button(mtm, "chevron.left", "Show Only Avatars", |l| l.toggle_compact());
        let footer = ui::stack(mtm, false, 0.0, &[&chevron]);

        let column = ui::stack(mtm, true, 0.0, &[]);
        let row = |view: &NSView, x: f64, y: f64| -> Retained<NSView> {
            let row = NSView::new(mtm);
            ui::fill(&row, view, (x, y));
            column.addArrangedSubview(&row);
            row.widthAnchor()
                .constraintEqualToAnchor(&column.widthAnchor())
                .setActive(true);
            row
        };
        let quick_row = row(&quick, 10.0, 6.0);
        let heading_row = row(&heading, 18.0, 4.0);
        let add_row = row(&add_narrow, 0.0, 4.0);
        let hint = row(&hint, 18.0, 6.0);
        row(&scroller, 0.0, 0.0);
        row(&footer, 10.0, 6.0);
        let side = NSView::new(mtm);
        below_the_title_bar(&side, &column);

        // -- The rest ----------------------------------------------------------

        let overview = Overview::new(mtm);
        let page = Page::new(mtm);
        let stage = NSView::new(mtm);
        ui::fill(&stage, &overview.view, (0.0, 0.0));
        ui::fill(&stage, page.view(), (0.0, 0.0));
        page.hide();
        let content = NSView::new(mtm);
        below_the_title_bar(&content, &stage);

        let strip = Strip::new(mtm);
        ui::size(&strip, None, Some(tabs::HEIGHT));
        for constraint in [
            strip.widthAnchor().constraintGreaterThanOrEqualToConstant(120.0),
            strip.widthAnchor().constraintLessThanOrEqualToConstant(10000.0),
        ] {
            constraint.setActive(true);
        }
        strip.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
        let overview_button = ui::button(mtm, "", || {
            if let Some(library) = existing() {
                library.go(Shown::Overview);
            }
        });
        overview_button.setImage(symbol("square.grid.2x2.fill", "Overview").as_deref());
        overview_button.setImagePosition(NSCellImagePosition::ImageOnly);
        overview_button.setButtonType(NSButtonType::PushOnPushOff);
        overview_button.setBezelStyle(NSBezelStyle::Toolbar);

        let split = NSSplitViewController::new(mtm);
        let controller_of = |view: &NSView| {
            let page = NSViewController::new(mtm);
            page.setView(view);
            page
        };
        let sidebar = NSSplitViewItem::sidebarWithViewController(&controller_of(&side));
        split.addSplitViewItem(&sidebar);
        let content = NSSplitViewItem::splitViewItemWithViewController(&controller_of(&content));
        content.setMinimumThickness(320.0);
        split.addSplitViewItem(&content);

        let this = Rc::new(Self {
            window,
            sidebar,
            table,
            quick,
            wide: vec![quick_row, heading_row],
            narrow: vec![add_row],
            hint,
            chevron,
            compact: Cell::new(compact_file().exists()),
            strip,
            overview_button,
            stage,
            overview,
            page,
            tabs: RefCell::default(),
            shown: RefCell::new(Shown::Overview),
            following: Cell::new(false),
            _controller: controller.clone(),
            profiles: RefCell::new(profile::load_all()),
            stale: Cell::new(false),
        });
        let _ = controller.ivars().set(this.clone());

        let window = &this.window;
        window.setContentViewController(Some(&split));
        window.setContentSize(NSSize::new(1200.0, 780.0));
        window.setContentMinSize(NSSize::new(560.0, 360.0));
        let toolbar = NSToolbar::initWithIdentifier(NSToolbar::alloc(mtm), ns_string!("main"));
        toolbar.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        toolbar.setDisplayMode(NSToolbarDisplayMode::IconOnly);
        toolbar.setAllowsUserCustomization(false);
        window.setToolbar(Some(&toolbar));
        window.setToolbarStyle(NSWindowToolbarStyle::Unified);
        window.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        window.center();
        window.setFrameAutosaveName(ns_string!("main"));
        this.size_sidebar();
        this.refresh();
        this
    }

    pub fn show(&self) {
        self.window.makeKeyAndOrderFront(None);
        sessions_changed();
    }

    pub fn show_overview(&self) {
        self.go(Shown::Overview);
        self.show();
    }

    pub fn focus_quick_connect(&self) {
        self.show();
        self.sidebar.setCollapsed(false);
        if self.compact.get() {
            self.toggle_compact();
        }
        self.window.makeFirstResponder(Some(&self.quick));
    }

    // -- The sidebar's two widths ----------------------------------------------

    pub fn is_compact(&self) -> bool {
        self.compact.get()
    }

    pub fn toggle_compact(&self) {
        let compact = !self.compact.get();
        self.compact.set(compact);
        let file = compact_file();
        let saved = if compact {
            std::fs::create_dir_all(profile::data_dir()).and_then(|()| std::fs::write(&file, ""))
        } else {
            std::fs::remove_file(&file)
        };
        if let Err(e) = saved {
            eprintln!("plainrdp: couldn't remember the sidebar's width: {e}");
        }
        self.size_sidebar();
        self.refresh();
    }

    fn size_sidebar(&self) {
        let compact = self.compact.get();
        // In an order that never has the least above the most.
        if compact {
            self.sidebar.setMinimumThickness(RAIL);
            self.sidebar.setMaximumThickness(RAIL);
        } else {
            self.sidebar.setMaximumThickness(320.0);
            self.sidebar.setMinimumThickness(220.0);
        }
        for view in &self.wide {
            view.setHidden(compact);
        }
        for view in &self.narrow {
            view.setHidden(!compact);
        }
        let (name, says) = if compact {
            ("chevron.right", "Show Full Sidebar")
        } else {
            ("chevron.left", "Show Only Avatars")
        };
        self.chevron.setImage(symbol(name, says).as_deref());
        self.chevron.setToolTip(Some(&ui::text(says)));
    }

    // -- What's shown ------------------------------------------------------------

    pub fn add_tab(&self, session: &Session, at: usize) {
        {
            let mut tabs = self.tabs.borrow_mut();
            let at = at.min(tabs.len());
            tabs.insert(at, session.id);
        }
        session.pane().setHidden(true);
        ui::fill(&self.stage, session.pane(), (0.0, 0.0));
        self.fill_tabs();
    }

    /// Shows the next one instead, if it was the one shown.
    pub fn remove_tab(&self, id: u32) {
        let (at, next) = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(at) = tabs.iter().position(|t| *t == id) else {
                return;
            };
            tabs.remove(at);
            (at, tabs.get(at).or(tabs.last()).copied())
        };
        let _ = at;
        if shows(id) {
            self.go(next.map_or(Shown::Overview, Shown::Session));
        }
        self.fill_tabs();
    }

    pub fn has_tabs(&self) -> bool {
        !self.tabs.borrow().is_empty()
    }

    /// To the next tab, or with -1 the one before. The Overview is the first.
    pub fn step(&self, by: isize) {
        let mut places = vec![Shown::Overview];
        places.extend(self.tabs.borrow().iter().copied().map(Shown::Session));
        let shown = self.shown.borrow().clone();
        let at = places.iter().position(|p| *p == shown).unwrap_or(0) as isize;
        let to = (at + by).rem_euclid(places.len() as isize);
        self.window.makeKeyAndOrderFront(None);
        self.go(places.swap_remove(to as usize));
    }

    /// Closes the tab chosen, or without one the window.
    pub fn close_shown(&self) {
        let shown = self.shown.borrow().clone();
        match shown {
            Shown::Session(id) => {
                if let Some(session) = window::find(id) {
                    session.close();
                }
            }
            Shown::Page(_) => self.go(Shown::Overview),
            Shown::Overview => self.window.performClose(None),
        }
    }

    fn go(&self, to: Shown) {
        let from = self.shown.replace(to.clone());
        for id in self.tabs.borrow().iter() {
            if let Some(session) = window::find(*id) {
                session.pane().setHidden(to != Shown::Session(*id));
            }
        }
        self.overview.view.setHidden(to != Shown::Overview);
        self.fill_page();
        self.fill_tabs();
        self.follow();
        match &to {
            Shown::Session(id) => {
                if let Some(session) = window::find(*id) {
                    session.came_up();
                }
            }
            Shown::Overview => {
                self.overview.reload();
                self.window.makeFirstResponder(None);
            }
            Shown::Page(_) => {}
        }
        if from != to {
            window::front_changed();
        }
    }

    /// The page of a connection that has no tab.
    fn fill_page(&self) {
        let shown = self.shown.borrow().clone();
        let Shown::Page(key) = shown else {
            return self.page.hide();
        };
        let found = self.profiles.borrow().iter().find(|p| p.key() == key).cloned();
        let Some(p) = found else {
            return self.go(Shown::Overview);
        };
        let with = |p: &Profile, run: fn(&Rc<Library>, Profile)| -> Box<dyn Fn()> {
            let p = p.clone();
            Box::new(move || {
                if let Some(library) = existing() {
                    run(&library, p.clone());
                }
            })
        };
        let face = avatar::of(&p, 72.0);
        // It's in a window of its own.
        if let Some(session) = window::of(&key) {
            let choices: Vec<Choice> = vec![
                (
                    "Show Window",
                    with(&p, |_, p| {
                        if let Some(session) = window::of(&p.key()) {
                            session.show();
                        }
                    }),
                ),
                (
                    "Move to Tab",
                    with(&p, |_, p| {
                        if let Some(session) = window::of(&p.key()) {
                            session.move_to_tab();
                        }
                    }),
                ),
            ];
            let title = format!("{} Is in Its Own Window", session.name());
            return self.page.show(&face, &title, &p.host_line(), false, choices);
        }
        let choices: Vec<Choice> = vec![
            ("Connect", with(&p, |l, p| window::open(l.window.mtm(), &p))),
            ("Edit Connection…", with(&p, Library::edit)),
        ];
        self.page.show(&face, &p.name, &p.host_line(), false, choices);
    }

    fn fill_tabs(&self) {
        let shown = self.shown.borrow().clone();
        let looks = self
            .tabs
            .borrow()
            .iter()
            .filter_map(|id| window::find(*id))
            .map(|session| {
                let p = session.profile();
                Look {
                    id: session.id,
                    tip: format!("{} — {}", p.name, p.host),
                    color: avatar::color(p.color_name()),
                    name: p.name,
                }
            })
            .collect();
        let chosen = match shown {
            Shown::Session(id) => Some(id),
            _ => None,
        };
        self.strip.fill(looks, chosen);
        self.overview_button.setState(if shown == Shown::Overview {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        // The window has no room for it, but Mission Control and menus show it.
        let name = match &shown {
            Shown::Session(id) => window::find(*id).map(|s| s.name()),
            Shown::Page(key) => self
                .profiles
                .borrow()
                .iter()
                .find(|p| p.key() == *key)
                .map(|p| p.name.clone()),
            Shown::Overview => None,
        };
        self.window.setTitle(&ui::text(name.as_deref().unwrap_or("PlainRDP")));
    }

    /// The sidebar's choice is what's shown.
    fn follow(&self) {
        let key = match &*self.shown.borrow() {
            Shown::Session(id) => window::find(*id).map(|s| s.profile().key()),
            Shown::Page(key) => Some(key.clone()),
            Shown::Overview => None,
        };
        let row = key.and_then(|key| self.profiles.borrow().iter().position(|p| p.key() == key));
        self.following.set(true);
        match row {
            Some(row) => {
                let rows = NSIndexSet::indexSetWithIndex(row);
                self.table.selectRowIndexes_byExtendingSelection(&rows, false);
                self.table.scrollRowToVisible(row as isize);
            }
            None => unsafe { self.table.deselectAll(None) },
        }
        self.following.set(false);
    }

    /// The user went to another connection in the sidebar.
    fn chosen(&self) {
        if self.following.get() {
            return;
        }
        let Some(p) = self.selected() else { return };
        match window::of(&p.key()) {
            Some(session) if session.is_in_tab() => {
                let id = session.id;
                self.go(Shown::Session(id));
                // The arrow keys go on in the sidebar; a click ends in the desktop.
                self.window.makeFirstResponder(Some(&self.table));
            }
            _ => self.go(Shown::Page(p.key())),
        }
    }

    /// Shows how everything is now.
    fn refresh(&self) {
        self.following.set(true);
        self.table.reloadData();
        self.following.set(false);
        let none = self.profiles.borrow().is_empty();
        self.hint.setHidden(!none || self.compact.get());
        self.overview.set_no_connections(none);
        self.fill_page();
        self.fill_tabs();
        self.follow();
        self.overview.reload();
    }

    fn quick_connect(&self) {
        let host = self.quick.stringValue().to_string().trim().to_string();
        if !host.is_empty() {
            self.quick.setStringValue(ns_string!(""));
            window::open(self.window.mtm(), &find(&host));
        }
    }

    /// Reads the connections again, and shows the page of one if it's given.
    fn reload(&self, select: Option<&str>) {
        *self.profiles.borrow_mut() = profile::load_all();
        let in_tab = |id: &str| window::of(id).is_some_and(|s| s.is_in_tab());
        let page = select.filter(|id| !matches!(*self.shown.borrow(), Shown::Session(_)) && !in_tab(id));
        if let Some(id) = page {
            self.go(Shown::Page(id.to_string()));
        }
        self.refresh();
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
        let state = window::of(&p.key()).map(|s| s.state());
        let dot = state.as_ref().map(|state| {
            let (color, says) = match state {
                State::Connected => (NSColor::systemGreenColor(), "Connected"),
                State::Connecting => (NSColor::systemYellowColor(), "Connecting"),
                State::Ended(why) => (NSColor::systemRedColor(), why.as_str()),
            };
            let dot = ui::image_view(mtm, &avatar::dot(&color, 8.0), 8.0);
            dot.setToolTip(Some(&ui::text(says)));
            dot
        });
        let cell = NSTableCellView::new(mtm);
        if self.compact.get() {
            let face = ui::image_view(mtm, &avatar::of(p, 34.0), 34.0);
            cell.addSubview(&face);
            face.centerXAnchor()
                .constraintEqualToAnchor(&cell.centerXAnchor())
                .setActive(true);
            face.centerYAnchor()
                .constraintEqualToAnchor(&cell.centerYAnchor())
                .setActive(true);
            if let Some(dot) = &dot {
                cell.addSubview(dot);
                dot.trailingAnchor()
                    .constraintEqualToAnchor(&face.trailingAnchor())
                    .setActive(true);
                dot.bottomAnchor()
                    .constraintEqualToAnchor(&face.bottomAnchor())
                    .setActive(true);
            }
            cell.setToolTip(Some(&ui::text(&format!("{} — {}", p.name, p.host))));
            return cell.into_super();
        }
        let face = ui::image_view(mtm, &avatar::of(p, 30.0), 30.0);
        let name = ui::label(mtm, &p.name);
        let detail = ui::label(
            mtm,
            &match state {
                Some(State::Ended(why)) => why,
                _ => p.host_line(),
            },
        );
        detail.setFont(Some(&NSFont::systemFontOfSize(NSFont::smallSystemFontSize())));
        detail.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let words = ui::stack(mtm, true, 1.0, &[&name, &detail]);
        let mut views: Vec<&NSView> = vec![&face, &words];
        if let Some(dot) = &dot {
            views.push(dot);
        }
        let stack = ui::stack(mtm, false, 10.0, &views);
        // The words take the room there is, which puts the dot at the end.
        words.setHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
        for label in [&name, &detail] {
            label.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
            label
                .setContentCompressionResistancePriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
        }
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

    /// Whether the window can close at once. If not, it asks, and closes after.
    fn may_close(&self) -> bool {
        let sessions: Vec<_> = window::all().into_iter().filter(|s| s.is_in_tab()).collect();
        let open = sessions.iter().filter(|s| s.is_connected()).count();
        let ids: Vec<u32> = sessions.iter().map(|s| s.id).collect();
        let close_all = move || {
            for session in ids.iter().filter_map(|id| window::find(*id)) {
                session.close();
            }
        };
        if open == 0 {
            close_all();
            return true;
        }
        let text = match open {
            1 => "This disconnects a session. Its apps usually keep running on the computer.".to_string(),
            n => format!("This disconnects {n} sessions. Their apps usually keep running on the computers."),
        };
        ui::confirm(&self.window, "Close the Window?", &text, "Close", move || {
            close_all();
            // The sheet that asked is still going away.
            on_main(|| {
                if let Some(library) = existing() {
                    library.window.close();
                }
            });
        });
        false
    }

    // -- Changing connections --------------------------------------------------

    /// Edits a session's connection, from its page.
    pub fn edit_from(self: &Rc<Self>, p: Profile) {
        self.show();
        self.edit(p);
    }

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

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_did_change(&self, _: &NSNotification) {
            if let Some(library) = self.ivars().get() {
                library.chosen();
            }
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

        /// Ending sessions takes more than a slip of the finger.
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, _: &NSWindow) -> bool {
            self.ivars().get().is_none_or(|l| l.may_close())
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _: &NSNotification) {
            window::front_changed();
        }

        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _: &NSNotification) {
            window::front_left();
        }

        /// It's on another display.
        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn did_change_backing_properties(&self, _: &NSNotification) {
            for session in window::all() {
                session.resized();
            }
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
        let library = self.ivars().get()?;
        let item = NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(self.mtm()), id);
        let (view, name): (&NSView, &str) = match id.to_string().as_str() {
            OVERVIEW => (&library.overview_button, "Overview"),
            TABS => (&library.strip, "Tabs"),
            _ => return None,
        };
        item.setView(Some(view));
        item.setLabel(&ui::text(name));
        if id.to_string() == OVERVIEW {
            item.setToolTip(Some(&ui::text(name)));
        }
        Some(item)
    }
}

/// Fills a pane of the window, but for what's under the title bar.
fn below_the_title_bar(outer: &NSView, inner: &NSView) {
    inner.setTranslatesAutoresizingMaskIntoConstraints(false);
    outer.addSubview(inner);
    let safe = outer.safeAreaLayoutGuide();
    for constraint in [
        inner.leadingAnchor().constraintEqualToAnchor(&safe.leadingAnchor()),
        inner.trailingAnchor().constraintEqualToAnchor(&safe.trailingAnchor()),
    ] {
        constraint.setActive(true);
    }
    for constraint in [
        inner.topAnchor().constraintEqualToAnchor(&safe.topAnchor()),
        inner.bottomAnchor().constraintEqualToAnchor(&safe.bottomAnchor()),
    ] {
        constraint.setActive(true);
    }
}

fn toolbar_items() -> Retained<NSArray<NSToolbarItemIdentifier>> {
    unsafe {
        NSArray::from_slice(&[
            NSToolbarSidebarTrackingSeparatorItemIdentifier,
            NSToolbarToggleSidebarItemIdentifier,
            ns_string!(OVERVIEW),
            ns_string!(TABS),
        ])
    }
}
