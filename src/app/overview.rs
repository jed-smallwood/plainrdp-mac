//! The Overview: every open session, live, in a grid. It can have a picture
//! behind it, and the sessions can let some of that through.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua,
    NSAppearanceNameDarkAqua, NSBezelStyle, NSBox, NSBoxType, NSButton, NSCellImagePosition, NSColor,
    NSControlStateValueOn, NSEvent, NSFont, NSImage, NSMenu, NSScrollView, NSTextField, NSTitlePosition, NSView,
    NSWindow, NSWindowOcclusionState,
};
use objc2_core_graphics::{CGColor, CGImage};
use objc2_foundation::{NSArray, NSData, NSPoint, NSRect, NSSize, ns_string};
use objc2_quartz_core::{
    CALayer, CATransaction, kCAFilterTrilinear, kCAGravityResizeAspect, kCAGravityResizeAspectFill,
};

use super::window::{self, Session, State};
use super::{avatar, later, rect, ui};
use crate::profile;

const MARGIN: f64 = 24.0;
const GAP: f64 = 20.0;
const NARROWEST: f64 = 260.0;
const WIDEST: f64 = 460.0;
/// Under the picture, for the name.
const CAPTION: f64 = 34.0;
/// The logo's size. Its pictures are twice this.
const LOGO: (f64, f64) = (180.0, 40.0);
const REFRESH: Duration = Duration::from_millis(500);

/// How solid the sessions are over a picture, in percent.
const OPACITIES: [u8; 4] = [100, 85, 80, 75];

pub struct Overview {
    pub view: Retained<Backdrop>,
    grid: Retained<Grid>,
    /// What's there without sessions.
    empty: Retained<NSView>,
    hint: Retained<NSTextField>,
    new: Retained<NSButton>,
    refreshing: Cell<bool>,
}

impl Overview {
    pub fn new(mtm: MainThreadMarker) -> Rc<Self> {
        let view = Backdrop::new(mtm);
        let grid = Grid::new(mtm);
        let scroller = NSScrollView::new(mtm);
        scroller.setDrawsBackground(false);
        scroller.setHasVerticalScroller(true);
        scroller.setAutohidesScrollers(true);
        // Under the sessions, so that it never covers one.
        let logo = ui::image_view(mtm, &logo(), LOGO.0);
        view.addSubview(&logo);
        ui::fill(&view, &scroller, (0.0, 0.0));
        let photo = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            ns_string!("photo"),
            Some(ns_string!("Background Picture")),
        );
        let button = ui::button(mtm, "", || {});
        button.setImage(photo.as_deref());
        button.setImagePosition(NSCellImagePosition::ImageOnly);
        button.setBezelStyle(NSBezelStyle::Circular);
        button.setToolTip(Some(ns_string!("Background Picture")));
        let place = button.clone();
        ui::on_use(&button, move || {
            let menu = NSMenu::new(mtm);
            super::library::fill_background_menu(&menu);
            menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(0.0, -6.0), Some(&place));
        });
        button.setTranslatesAutoresizingMaskIntoConstraints(false);
        view.addSubview(&button);
        button
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&view.trailingAnchor(), -18.0)
            .setActive(true);
        button
            .bottomAnchor()
            .constraintEqualToAnchor_constant(&view.bottomAnchor(), -18.0)
            .setActive(true);
        logo.trailingAnchor()
            .constraintEqualToAnchor_constant(&button.leadingAnchor(), -14.0)
            .setActive(true);
        logo.centerYAnchor()
            .constraintEqualToAnchor(&button.centerYAnchor())
            .setActive(true);
        grid.setTranslatesAutoresizingMaskIntoConstraints(true);
        grid.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable);
        scroller.setDocumentView(Some(&grid));

        let hint = ui::label(mtm, "");
        hint.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let new = ui::button(mtm, "New Connection…", move || {
            super::library::get(mtm).new_connection()
        });
        new.setBezelColor(Some(&NSColor::controlAccentColor()));
        let empty = ui::stack(mtm, true, 12.0, &[&hint, &new]);
        empty.setAlignment(objc2_app_kit::NSLayoutAttribute::CenterX);
        empty.setTranslatesAutoresizingMaskIntoConstraints(false);
        view.addSubview(&empty);
        empty
            .centerXAnchor()
            .constraintEqualToAnchor(&view.centerXAnchor())
            .setActive(true);
        empty
            .centerYAnchor()
            .constraintEqualToAnchor(&view.centerYAnchor())
            .setActive(true);

        let this = Rc::new(Self {
            view,
            grid,
            empty: empty.into_super(),
            hint,
            new,
            refreshing: Cell::new(false),
        });
        this.load_background();
        this
    }

    pub fn set_no_connections(&self, none: bool) {
        self.hint.setStringValue(&ui::text(if none {
            "No saved connections yet."
        } else {
            "Click a connection in the sidebar to connect. Right-click it for more."
        }));
        self.new.setHidden(!none);
    }

    /// Fills the grid again: sessions came, went or changed.
    pub fn reload(self: &Rc<Self>) {
        let mut sessions = window::all();
        sessions.sort_by_key(|s| s.name().to_lowercase());
        let picture = background().is_some();
        let opacity = if picture { opacity() } else { 100 };
        self.grid.fill(&sessions, opacity);
        self.empty.setHidden(!sessions.is_empty());
        self.refresh();
    }

    /// Keeps the pictures up to date while anyone can see them.
    fn refresh(self: &Rc<Self>) {
        if self.refreshing.get() || !self.grid.refresh() {
            return;
        }
        self.refreshing.set(true);
        let weak = super::MainOnly::new(Rc::downgrade(self));
        later(REFRESH, move || {
            if let Some(this) = weak.take().upgrade() {
                this.refreshing.set(false);
                this.refresh();
            }
        });
    }

    pub fn load_background(&self) {
        let image = background().and_then(|path| ui::open_image(&path));
        self.view.show(image.as_deref());
    }

    pub fn choose_background(self: &Rc<Self>, window: &NSWindow) {
        let (this, owner) = (self.clone(), window.retain());
        ui::choose_files(
            window,
            "Choose a picture to show behind the Overview.",
            &[ui::picture_type()],
            false,
            move |paths| {
                let Some(path) = paths.into_iter().next() else { return };
                match set_background(&path) {
                    Ok(()) => this.background_changed(),
                    Err(e) => ui::tell(owner.mtm(), Some(&owner), "Couldn’t Use That Picture", &e),
                }
            },
        );
    }

    pub fn remove_background(self: &Rc<Self>) {
        if let Some(path) = background()
            && let Err(e) = std::fs::remove_file(&path)
        {
            eprintln!("plainrdp: couldn't delete {}: {e}", path.display());
        }
        self.background_changed();
    }

    fn background_changed(self: &Rc<Self>) {
        self.load_background();
        self.reload();
    }

    /// The choices about the picture, for a right-click and the View menu.
    pub fn fill_menu(self: &Rc<Self>, menu: &NSMenu, window: &NSWindow) {
        let (this, owner) = (self.clone(), window.retain());
        let choose = Box::new(move || this.choose_background(&owner));
        ui::menu_item(menu, "Choose Background Picture…", Some(choose));
        let any = background().is_some();
        let this = self.clone();
        let remove: Option<Box<dyn Fn()>> = if any {
            Some(Box::new(move || this.remove_background()))
        } else {
            None
        };
        ui::menu_item(menu, "Remove Background Picture", remove);
        let choices = NSMenu::new(menu.mtm());
        for percent in OPACITIES {
            let this = self.clone();
            let run: Option<Box<dyn Fn()>> = if any {
                Some(Box::new(move || {
                    set_opacity(percent);
                    this.reload();
                }))
            } else {
                None
            };
            let item = ui::menu_item(&choices, &format!("{percent}%"), run);
            if percent == opacity() {
                item.setState(NSControlStateValueOn);
            }
        }
        ui::menu_item(menu, "Session Opacity", None).setSubmenu(Some(&choices));
    }
}

/// The logo for light or dark, whichever it's drawn in.
fn logo() -> Retained<NSImage> {
    let open = |png: &[u8]| NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(png));
    let light = open(include_bytes!("../../data/logo-light.png"));
    let dark = open(include_bytes!("../../data/logo-dark.png"));
    let paint = RcBlock::new(move |area: NSRect| {
        let names = unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] };
        let now = NSAppearance::currentDrawingAppearance();
        let best = now.bestMatchFromAppearancesWithNames(&NSArray::from_slice(&names));
        let is_dark = best.is_some_and(|b| &*b == names[1]);
        if let Some(logo) = if is_dark { &dark } else { &light } {
            logo.drawInRect(area);
        }
        Bool::YES
    });
    let logo = NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(LOGO.0, LOGO.1), false, &paint);
    logo.setAccessibilityDescription(Some(ns_string!("PlainRDP")));
    logo
}

// -- The picture behind it -----------------------------------------------------

/// A copy of the picture chosen, with the original's extension.
fn background() -> Option<PathBuf> {
    std::fs::read_dir(profile::data_dir())
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_file() && p.file_stem().is_some_and(|s| s == "overview-background"))
}

fn set_background(source: &Path) -> Result<(), String> {
    ui::open_image(source).ok_or_else(|| format!("{} isn’t a picture that PlainRDP can use.", source.display()))?;
    let extension = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("picture")
        .to_lowercase();
    let copy = profile::data_dir().join(format!("overview-background.{extension}"));
    let put = || {
        std::fs::create_dir_all(profile::data_dir())?;
        if let Some(old) = background() {
            std::fs::remove_file(old)?;
        }
        std::fs::copy(source, &copy)
    };
    put().map(|_| ()).map_err(|e| format!("It couldn’t be copied: {e}."))
}

fn opacity_file() -> PathBuf {
    profile::data_dir().join("overview-opacity")
}

fn opacity() -> u8 {
    let saved = std::fs::read_to_string(opacity_file()).unwrap_or_default();
    let saved = saved.trim().parse().ok();
    saved.filter(|p| OPACITIES.contains(p)).unwrap_or(OPACITIES[0])
}

fn set_opacity(percent: u8) {
    if let Err(e) = std::fs::write(opacity_file(), percent.to_string()) {
        eprintln!("plainrdp: couldn't remember the opacity: {e}");
    }
}

define_class!(
    /// Shows the picture.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPBackdrop"]
    #[ivars = RefCell<Option<Retained<CALayer>>>]
    pub struct Backdrop;

    unsafe impl NSObjectProtocol for Backdrop {}

    impl Backdrop {
        /// The colour over the picture depends on light or dark.
        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {
            if let (Some(layer), Some(veil)) = (self.layer(), &*self.ivars().borrow()) {
                veil.setFrame(layer.bounds());
                let shade = NSColor::windowBackgroundColor().colorWithAlphaComponent(0.2);
                veil.setBackgroundColor(Some(&shade.CGColor()));
            }
        }

        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.setNeedsDisplay(true);
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, _: &NSEvent) -> Option<Retained<NSMenu>> {
            let menu = NSMenu::new(self.mtm());
            super::library::fill_background_menu(&menu);
            Some(menu)
        }
    }
);

impl Backdrop {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.setWantsLayer(true);
        this
    }

    fn show(&self, image: Option<&NSImage>) {
        let Some(layer) = self.layer() else { return };
        layer.setContentsGravity(unsafe { kCAGravityResizeAspectFill });
        layer.setMasksToBounds(true);
        unsafe { layer.setContents(image.map(|i| i as &AnyObject)) };
        if let Some(old) = self.ivars().take() {
            old.removeFromSuperlayer();
        }
        if image.is_some() {
            let veil = CALayer::new();
            layer.insertSublayer_atIndex(&veil, 0);
            *self.ivars().borrow_mut() = Some(veil);
        }
        self.setNeedsDisplay(true);
    }
}

// -- The sessions --------------------------------------------------------------

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPGrid"]
    #[ivars = RefCell<Vec<Retained<Tile>>>]
    struct Grid;

    unsafe impl NSObjectProtocol for Grid {}

    impl Grid {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let height = self.arrange(size.width);
            let _: () = unsafe { msg_send![super(self), setFrameSize: NSSize::new(size.width, height)] };
        }
    }
);

impl Grid {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::default());
        unsafe { msg_send![super(this), init] }
    }

    fn fill(&self, sessions: &[Rc<Session>], opacity: u8) {
        for tile in self.ivars().take() {
            tile.removeFromSuperview();
        }
        let tiles: Vec<_> = sessions.iter().map(|s| Tile::new(self.mtm(), s, opacity)).collect();
        for tile in &tiles {
            self.addSubview(tile);
        }
        *self.ivars().borrow_mut() = tiles;
        self.setFrameSize(self.frame().size);
    }

    /// Places the tiles, and returns the height they take.
    fn arrange(&self, width: f64) -> f64 {
        let tiles = self.ivars().borrow();
        let (columns, side) = columns(width, tiles.len());
        let height = side * 10.0 / 16.0 + CAPTION;
        for (i, tile) in tiles.iter().enumerate() {
            let (column, row) = ((i % columns) as f64, (i / columns) as f64);
            tile.place(rect(
                MARGIN + column * (side + GAP),
                MARGIN + row * (height + GAP),
                side,
                height,
            ));
        }
        let rows = tiles.len().div_ceil(columns) as f64;
        rows * (height + GAP) + 2.0 * MARGIN - GAP
    }

    /// Whether to come back for more.
    fn refresh(&self) -> bool {
        for tile in self.ivars().borrow().iter() {
            tile.refresh();
        }
        let seen = !self.isHiddenOrHasHiddenAncestor()
            && self
                .window()
                .is_some_and(|w| w.occlusionState().contains(NSWindowOcclusionState::Visible));
        seen && !self.ivars().borrow().is_empty()
    }
}

/// How many tiles fit next to each other, and how wide they are.
fn columns(width: f64, count: usize) -> (usize, f64) {
    let room = (width - 2.0 * MARGIN).max(NARROWEST);
    let most = (((room + GAP) / (NARROWEST + GAP)).floor() as usize).max(1);
    let columns = most.min(count.max(1));
    let side = (room - GAP * (columns - 1) as f64) / columns as f64;
    (columns, side.min(WIDEST).floor())
}

struct TileParts {
    session: u32,
    picture: Retained<NSView>,
    color: Retained<NSColor>,
    face: Retained<NSView>,
    row: Retained<NSView>,
    status: Retained<NSTextField>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPTile"]
    #[ivars = TileParts]
    struct Tile;

    unsafe impl NSObjectProtocol for Tile {}

    impl Tile {
        /// Layers don't follow light and dark by themselves.
        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.outline();
        }

        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool {
            true
        }

        /// So that the up comes here too.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _: &NSEvent) {}

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let at = self.convertPoint_fromView(event.locationInWindow(), None);
            let size = self.bounds().size;
            if (0.0..=size.width).contains(&at.x) && (0.0..=size.height).contains(&at.y) {
                self.open();
            }
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            self.open();
            true
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, _: &NSEvent) -> Option<Retained<NSMenu>> {
            self.menu()
        }
    }
);

impl Tile {
    fn new(mtm: MainThreadMarker, session: &Rc<Session>, opacity: u8) -> Retained<Self> {
        let p = session.profile();
        let picture = NSView::new(mtm);
        picture.setWantsLayer(true);
        if let Some(layer) = picture.layer() {
            layer.setCornerRadius(8.0);
            layer.setMasksToBounds(true);
            layer.setBorderWidth(2.0);
            layer.setBackgroundColor(Some(&CGColor::new_generic_gray(0.12, 1.0)));
            layer.setContentsGravity(unsafe { kCAGravityResizeAspect });
            layer.setMinificationFilter(unsafe { kCAFilterTrilinear });
        }
        picture.setAlphaValue(f64::from(opacity) / 100.0);
        let face = ui::image_view(mtm, &avatar::of(&p, 64.0), 64.0);
        let small = ui::image_view(mtm, &avatar::of(&p, 18.0), 18.0);
        let name = ui::label(mtm, &p.name);
        name.setFont(Some(&NSFont::boldSystemFontOfSize(NSFont::systemFontSize())));
        let status = ui::label(mtm, "");
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let words = ui::stack(mtm, false, 6.0, &[&small, &name, &status]);
        // Over a picture, it needs something behind it.
        let row = NSBox::new(mtm);
        row.setBoxType(NSBoxType::Custom);
        row.setTitlePosition(NSTitlePosition::NoTitle);
        row.setBorderWidth(0.0);
        row.setCornerRadius(7.0);
        row.setContentViewMargins(NSSize::ZERO);
        if background().is_some() {
            row.setFillColor(&NSColor::windowBackgroundColor().colorWithAlphaComponent(0.7));
        }
        let inside = row.contentView().expect("a box has a content view");
        words.setTranslatesAutoresizingMaskIntoConstraints(false);
        inside.addSubview(&words);
        words
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&inside.leadingAnchor(), 8.0)
            .setActive(true);
        words
            .trailingAnchor()
            .constraintLessThanOrEqualToAnchor_constant(&inside.trailingAnchor(), -8.0)
            .setActive(true);
        words
            .centerYAnchor()
            .constraintEqualToAnchor(&inside.centerYAnchor())
            .setActive(true);

        let this = Self::alloc(mtm).set_ivars(TileParts {
            session: session.id,
            picture: picture.clone(),
            color: avatar::color(p.color_name()),
            face: face.clone().into_super().into_super(),
            row: row.clone().into_super(),
            status,
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.addSubview(&picture);
        this.addSubview(&face);
        this.addSubview(&row);
        for view in [&*face as &NSView, &row] {
            view.setTranslatesAutoresizingMaskIntoConstraints(false);
        }
        this.setToolTip(Some(&ui::text(&format!("{} — {}", p.name, p.host))));
        this.setAccessibilityElement(true);
        this.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
        this.setAccessibilityLabel(Some(&ui::text(&p.name)));
        // Centred in the picture, and under it.
        face.centerXAnchor()
            .constraintEqualToAnchor(&this.centerXAnchor())
            .setActive(true);
        face.centerYAnchor()
            .constraintEqualToAnchor_constant(&this.centerYAnchor(), -CAPTION / 2.0)
            .setActive(true);
        row.leadingAnchor()
            .constraintEqualToAnchor(&this.leadingAnchor())
            .setActive(true);
        row.trailingAnchor()
            .constraintEqualToAnchor(&this.trailingAnchor())
            .setActive(true);
        row.heightAnchor()
            .constraintEqualToConstant(CAPTION - 6.0)
            .setActive(true);
        row.bottomAnchor()
            .constraintEqualToAnchor(&this.bottomAnchor())
            .setActive(true);
        this.outline();
        this
    }

    fn outline(&self) {
        let (picture, color) = (self.ivars().picture.clone(), self.ivars().color.clone());
        let paint = RcBlock::new(move || {
            if let Some(layer) = picture.layer() {
                layer.setBorderColor(Some(&color.CGColor()));
            }
        });
        self.effectiveAppearance().performAsCurrentDrawingAppearance(&paint);
    }

    fn menu(&self) -> Option<Retained<NSMenu>> {
        let session = window::find(self.ivars().session)?;
        let menu = NSMenu::new(self.mtm());
        let show = session.clone();
        ui::menu_item(&menu, "Show", Some(Box::new(move || show.show())));
        ui::menu_item(&menu, "Disconnect", Some(Box::new(move || session.close())));
        Some(menu)
    }

    fn open(&self) {
        if let Some(session) = window::find(self.ivars().session) {
            session.show();
        }
    }

    fn place(&self, frame: NSRect) {
        self.setFrame(frame);
        let size = NSSize::new(frame.size.width, frame.size.height - CAPTION);
        self.ivars().picture.setFrame(NSRect::new(NSPoint::ZERO, size));
        self.ivars().row.setNeedsLayout(true);
    }

    fn refresh(&self) {
        let parts = self.ivars();
        let Some(session) = window::find(parts.session) else {
            return;
        };
        let state = session.state();
        let image = if state == State::Connected {
            session.image()
        } else {
            None
        };
        parts.face.setHidden(image.is_some());
        let status = match state {
            State::Connecting => "Connecting…".to_string(),
            State::Connected => String::new(),
            State::Ended(title) => title,
        };
        parts.status.setStringValue(&ui::text(&status));
        unsafe { self.setAccessibilityValue(Some(&*ui::text(&status) as &AnyObject)) };
        let Some(layer) = parts.picture.layer() else { return };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let contents = image
            .as_ref()
            .map(|i: &objc2_core_foundation::CFRetained<CGImage>| -> &AnyObject { (**i).as_ref() });
        unsafe { layer.setContents(contents) };
        CATransaction::commit();
    }
}
