//! Small helpers for building windows out of AppKit's views.

use std::path::{Path, PathBuf};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSButton, NSColor, NSControl, NSFont, NSImage, NSImageScaling,
    NSImageView, NSLayoutAttribute, NSLineBreakMode, NSMenu, NSMenuItem, NSModalResponseOK, NSOpenPanel, NSPopUpButton,
    NSStackView, NSTextField, NSUserInterfaceLayoutOrientation, NSView, NSWindow,
};
use objc2_foundation::{NSArray, NSObject, NSString, ns_string};
use objc2_uniform_type_identifiers::UTType;

pub fn text(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

// -- What controls do ----------------------------------------------------------

define_class!(
    /// Runs a closure when a control or menu item is used.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPAction"]
    #[ivars = Box<dyn Fn()>]
    struct Action;

    unsafe impl NSObjectProtocol for Action {}

    impl Action {
        #[unsafe(method(run:))]
        fn run(&self, _: Option<&AnyObject>) {
            (self.ivars())();
        }
    }
);

impl Action {
    /// Lives as long as `owner`, which only refers to it.
    fn of(mtm: MainThreadMarker, owner: &AnyObject, run: impl Fn() + 'static) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Box::new(run));
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        static KEY: u8 = 0;
        // SAFETY: both are objects, and the key is only an address.
        unsafe {
            objc2::ffi::objc_setAssociatedObject(
                std::ptr::from_ref(owner).cast_mut(),
                (&raw const KEY).cast(),
                Retained::as_ptr(&this).cast_mut().cast(),
                objc2::ffi::OBJC_ASSOCIATION_RETAIN_NONATOMIC,
            );
        }
        this
    }
}

pub fn on_use(control: &NSControl, run: impl Fn() + 'static) {
    let action = Action::of(control.mtm(), control, run);
    unsafe {
        control.setTarget(Some(&action));
        control.setAction(Some(sel!(run:)));
    }
}

/// Adds an item to a menu. Without anything to run, it's greyed out.
pub fn menu_item(menu: &NSMenu, title: &str, run: Option<Box<dyn Fn()>>) -> Retained<NSMenuItem> {
    let item = NSMenuItem::new(menu.mtm());
    item.setTitle(&text(title));
    if let Some(run) = run {
        let action = Action::of(menu.mtm(), &item, run);
        unsafe {
            item.setTarget(Some(&action));
            item.setAction(Some(sel!(run:)));
        }
    }
    menu.addItem(&item);
    item
}

// -- Views -----------------------------------------------------------------------

pub fn label(mtm: MainThreadMarker, s: &str) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&text(s), mtm);
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label
}

/// Small grey text that wraps.
pub fn note(mtm: MainThreadMarker, s: &str, width: f64) -> Retained<NSTextField> {
    let note = NSTextField::wrappingLabelWithString(&text(s), mtm);
    note.setFont(Some(&NSFont::systemFontOfSize(NSFont::smallSystemFontSize())));
    note.setTextColor(Some(&NSColor::secondaryLabelColor()));
    note.setPreferredMaxLayoutWidth(width);
    note.setSelectable(false);
    note
}

pub fn button(mtm: MainThreadMarker, title: &str, run: impl Fn() + 'static) -> Retained<NSButton> {
    let button = unsafe { NSButton::buttonWithTitle_target_action(&text(title), None, None, mtm) };
    on_use(&button, run);
    button
}

pub fn popup(mtm: MainThreadMarker, choices: &[&str], chosen: usize) -> Retained<NSPopUpButton> {
    let popup =
        NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), super::rect(0.0, 0.0, 10.0, 24.0), false);
    for choice in choices {
        popup.addItemWithTitle(&text(choice));
    }
    popup.selectItemAtIndex(chosen as isize);
    popup
}

pub fn image_view(mtm: MainThreadMarker, image: &NSImage, side: f64) -> Retained<NSImageView> {
    let view = NSImageView::imageViewWithImage(image, mtm);
    view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    size(&view, Some(side), Some(side));
    view
}

pub fn stack(mtm: MainThreadMarker, vertical: bool, spacing: f64, views: &[&NSView]) -> Retained<NSStackView> {
    let stack = NSStackView::stackViewWithViews(&NSArray::from_slice(views), mtm);
    if vertical {
        stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        stack.setAlignment(NSLayoutAttribute::Leading);
    }
    stack.setSpacing(spacing);
    stack
}

/// Fixes a view's width, height or both.
pub fn size(view: &NSView, width: Option<f64>, height: Option<f64>) {
    view.setTranslatesAutoresizingMaskIntoConstraints(false);
    if let Some(width) = width {
        view.widthAnchor().constraintEqualToConstant(width).setActive(true);
    }
    if let Some(height) = height {
        view.heightAnchor().constraintEqualToConstant(height).setActive(true);
    }
}

/// Puts a view into another, filling it but for a margin.
pub fn fill(outer: &NSView, inner: &NSView, (x, y): (f64, f64)) {
    inner.setTranslatesAutoresizingMaskIntoConstraints(false);
    outer.addSubview(inner);
    let edges = [
        inner
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&outer.leadingAnchor(), x),
        inner
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&outer.trailingAnchor(), -x),
    ];
    let ends = [
        inner
            .topAnchor()
            .constraintEqualToAnchor_constant(&outer.topAnchor(), y),
        inner
            .bottomAnchor()
            .constraintEqualToAnchor_constant(&outer.bottomAnchor(), -y),
    ];
    for c in edges.iter().chain(&ends) {
        c.setActive(true);
    }
}

// -- Questions ---------------------------------------------------------------------

/// Says something went wrong, on the window if it's given.
pub fn tell(mtm: MainThreadMarker, window: Option<&NSWindow>, title: &str, message: &str) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&text(title));
    alert.setInformativeText(&text(message));
    match window {
        Some(window) => alert.beginSheetModalForWindow_completionHandler(window, None),
        None => {
            alert.runModal();
        }
    }
}

/// Asks before something that can't be undone.
pub fn confirm(window: &NSWindow, title: &str, message: &str, yes: &str, run: impl Fn() + 'static) {
    let alert = NSAlert::new(window.mtm());
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&text(title));
    alert.setInformativeText(&text(message));
    let button = alert.addButtonWithTitle(&text(yes));
    button.setHasDestructiveAction(true);
    alert.addButtonWithTitle(ns_string!("Cancel"));
    let done = RcBlock::new(move |answer| {
        if answer == NSAlertFirstButtonReturn {
            run();
        }
    });
    alert.beginSheetModalForWindow_completionHandler(window, Some(&done));
}

/// Lets the user choose files of these types.
pub fn choose_files(
    window: &NSWindow,
    message: &str,
    types: &[Retained<UTType>],
    several: bool,
    run: impl Fn(Vec<PathBuf>) + 'static,
) {
    let panel = NSOpenPanel::openPanel(window.mtm());
    panel.setMessage(Some(&text(message)));
    panel.setAllowsMultipleSelection(several);
    panel.setAllowedContentTypes(&NSArray::from_retained_slice(types));
    let chosen = panel.clone();
    let done = RcBlock::new(move |answer| {
        if answer == NSModalResponseOK {
            let urls = chosen.URLs();
            let paths = urls
                .iter()
                .filter_map(|url| url.path())
                .map(|p| PathBuf::from(p.to_string()));
            run(paths.collect());
        }
    });
    panel.beginSheetModalForWindow_completionHandler(window, &done);
}

pub fn rdp_type() -> Retained<UTType> {
    UTType::typeWithFilenameExtension(ns_string!("rdp")).expect("any extension has a type")
}

pub fn picture_type() -> Retained<UTType> {
    UTType::typeWithIdentifier(ns_string!("public.image")).expect("macOS knows pictures")
}

pub fn open_image(path: &Path) -> Option<Retained<NSImage>> {
    let image = NSImage::initWithContentsOfFile(NSImage::alloc(), &text(&path.to_string_lossy()))?;
    let size = image.size();
    (image.isValid() && size.width > 0.0 && size.height > 0.0).then_some(image)
}
