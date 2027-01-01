//! The tabs in the main window's title bar, one for each open session. Each has a
//! line in its connection's colour. They can be put in another order, or dragged
//! out to become windows.

use std::cell::{Cell, RefCell};

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityRadioButtonRole, NSAccessibilityTabGroupRole, NSBezierPath, NSButton, NSColor,
    NSEvent, NSFont, NSFontWeightMedium, NSImage, NSMenu, NSTextAlignment, NSTextField, NSTrackingArea,
    NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{NSNumber, NSPoint, NSRect, NSSize, ns_string};

use super::{library, rect, ui};

pub const HEIGHT: f64 = 34.0;
const GAP: f64 = 4.0;
const LINE: f64 = 3.0;
/// Left free at the end, to move the window by.
const HANDLE: f64 = 36.0;
/// How far from the tabs one has to be dragged to come out.
const PULL: f64 = 36.0;

/// What a tab shows.
pub struct Look {
    pub id: u32,
    pub name: String,
    pub tip: String,
    pub color: Retained<NSColor>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPTabStrip"]
    #[ivars = RefCell<Vec<Retained<Tab>>>]
    pub struct Strip;

    unsafe impl NSObjectProtocol for Strip {}

    impl Strip {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.arrange();
        }
    }
);

impl Strip {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.setAccessibilityElement(true);
        this.setAccessibilityRole(Some(unsafe { NSAccessibilityTabGroupRole }));
        this.setAccessibilityLabel(Some(ns_string!("Sessions")));
        this
    }

    /// Shows these tabs in this order. Those that stay keep their views, as one may
    /// be under the mouse.
    pub fn fill(&self, looks: Vec<Look>, chosen: Option<u32>) {
        let mut old = self.ivars().take();
        let mut tabs = Vec::new();
        for look in looks {
            let tab = match old.iter().position(|t| t.ivars().id == look.id) {
                Some(i) => old.swap_remove(i),
                None => {
                    let tab = Tab::new(self.mtm(), look.id);
                    self.addSubview(&tab);
                    tab
                }
            };
            tab.show(&look, chosen == Some(look.id));
            tabs.push(tab);
        }
        for gone in old {
            gone.removeFromSuperview();
        }
        *self.ivars().borrow_mut() = tabs;
        self.arrange();
    }

    /// The width of a tab, with the gap after it.
    fn step(&self, count: usize) -> f64 {
        ((self.bounds().size.width - HANDLE) / count.max(1) as f64).max(1.0)
    }

    fn arrange(&self) {
        let tabs = self.ivars().borrow().clone();
        let step = self.step(tabs.len());
        let top = ((self.bounds().size.height - HEIGHT) / 2.0).floor();
        for (i, tab) in tabs.iter().enumerate() {
            tab.setFrame(rect(
                (i as f64 * step).floor(),
                top,
                (step - GAP).max(1.0).floor(),
                HEIGHT,
            ));
        }
    }

    /// Which place a point is at.
    fn place(&self, x: f64) -> usize {
        let count = self.ivars().borrow().len();
        ((x / self.step(count)).max(0.0) as usize).min(count.saturating_sub(1))
    }
}

pub struct Parts {
    id: u32,
    name: Retained<NSTextField>,
    close: Retained<NSButton>,
    color: RefCell<Retained<NSColor>>,
    chosen: Cell<bool>,
    hovered: Cell<bool>,
    /// Where the mouse went down on it, in the window.
    grabbed: Cell<Option<NSPoint>>,
    tracking: RefCell<Option<Retained<NSTrackingArea>>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPTab"]
    #[ivars = Parts]
    pub struct Tab;

    unsafe impl NSObjectProtocol for Tab {}

    impl Tab {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        /// Dragging it moves the tab.
        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            false
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            let parts = self.ivars();
            parts
                .close
                .setFrame(rect(8.0, ((size.height - LINE - 16.0) / 2.0).floor(), 16.0, 16.0));
            let height = parts.name.intrinsicContentSize().height;
            parts.name.setFrame(rect(
                28.0,
                ((size.height - LINE - height) / 2.0).floor(),
                (size.width - 56.0).max(0.0),
                height,
            ));
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            self.draw();
        }

        /// Its name doesn't take clicks.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, at: NSPoint) -> Option<Retained<NSView>> {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: at] };
            let close: &NSView = &self.ivars().close;
            hit.map(|h| if &*h == close { h } else { self.as_view() })
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            if self.ivars().tracking.borrow().is_some() {
                return;
            }
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    NSRect::ZERO,
                    NSTrackingAreaOptions::MouseEnteredAndExited
                        | NSTrackingAreaOptions::ActiveInActiveApp
                        | NSTrackingAreaOptions::InVisibleRect,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *self.ivars().tracking.borrow_mut() = Some(area);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _: &NSEvent) {
            self.hover(true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _: &NSEvent) {
            self.hover(false);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.ivars().grabbed.set(Some(event.locationInWindow()));
            library::choose_tab(self.ivars().id);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.dragged(event);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _: &NSEvent) {
            self.ivars().grabbed.set(None);
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, _: &NSEvent) -> Option<Retained<NSMenu>> {
            library::tab_menu(self.mtm(), self.ivars().id)
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            library::choose_tab(self.ivars().id);
            true
        }
    }
);

impl Tab {
    fn new(mtm: MainThreadMarker, id: u32) -> Retained<Self> {
        let name = ui::label(mtm, "");
        name.setAlignment(NSTextAlignment::Center);
        let cross = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            ns_string!("xmark"),
            Some(ns_string!("Close Tab")),
        );
        let close = ui::button(mtm, "", move || library::close_tab(id));
        close.setBordered(false);
        close.setImage(cross.as_deref());
        close.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageOnly);
        close.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        close.setToolTip(Some(ns_string!("Close Tab")));
        close.setHidden(true);

        let this = Self::alloc(mtm).set_ivars(Parts {
            id,
            name: name.clone(),
            close: close.clone(),
            color: RefCell::new(NSColor::clearColor()),
            chosen: Cell::new(false),
            hovered: Cell::new(false),
            grabbed: Cell::new(None),
            tracking: RefCell::default(),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.addSubview(&name);
        this.addSubview(&close);
        this.setAccessibilityElement(true);
        this.setAccessibilityRole(Some(unsafe { NSAccessibilityRadioButtonRole }));
        this
    }

    fn as_view(&self) -> Retained<NSView> {
        let view: &NSView = self;
        objc2::Message::retain(view)
    }

    fn show(&self, look: &Look, chosen: bool) {
        let parts = self.ivars();
        parts.name.setStringValue(&ui::text(&look.name));
        let weight = if chosen {
            unsafe { NSFontWeightMedium }
        } else {
            unsafe { objc2_app_kit::NSFontWeightRegular }
        };
        let font = NSFont::systemFontOfSize_weight(NSFont::systemFontSize(), weight);
        parts.name.setFont(Some(&font));
        let color = if chosen {
            NSColor::labelColor()
        } else {
            NSColor::secondaryLabelColor()
        };
        parts.name.setTextColor(Some(&color));
        *parts.color.borrow_mut() = look.color.clone();
        parts.chosen.set(chosen);
        parts.close.setHidden(!chosen && !parts.hovered.get());
        self.setToolTip(Some(&ui::text(&look.tip)));
        self.setAccessibilityLabel(Some(&ui::text(&look.name)));
        let value = NSNumber::new_bool(chosen);
        unsafe { self.setAccessibilityValue(Some(&value)) };
        self.setNeedsDisplay(true);
    }

    fn hover(&self, on: bool) {
        self.ivars().hovered.set(on);
        self.ivars().close.setHidden(!on && !self.ivars().chosen.get());
        self.setNeedsDisplay(true);
    }

    /// Its background, and the line in the connection's colour. All of these
    /// colours follow light and dark by themselves.
    fn draw(&self) {
        let (parts, size) = (self.ivars(), self.bounds().size);
        let chosen = parts.chosen.get();
        let shade = match (chosen, parts.hovered.get()) {
            (true, _) => 0.10,
            (_, true) => 0.05,
            _ => 0.0,
        };
        let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(self.bounds(), 7.0, 7.0);
        NSColor::labelColor().colorWithAlphaComponent(shade).setFill();
        shape.fill();
        let line = rect(9.0, size.height - LINE, (size.width - 18.0).max(0.0), LINE);
        let strength = if chosen { 1.0 } else { 0.45 };
        parts.color.borrow().colorWithAlphaComponent(strength).setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(line, LINE / 2.0, LINE / 2.0).fill();
    }

    fn dragged(&self, event: &NSEvent) {
        let (id, at) = (self.ivars().id, event.locationInWindow());
        let Some(from) = self.ivars().grabbed.get() else { return };
        let strip = unsafe { self.superview() }.and_then(|v| v.downcast::<Strip>().ok());
        let (Some(strip), Some(window)) = (strip, self.window()) else {
            return;
        };
        let here = strip.convertPoint_fromView(at, None);
        let size = strip.bounds().size;
        let out = here.y < -PULL || here.y > size.height + PULL || here.x < -PULL || here.x > size.width + PULL;
        if out {
            self.ivars().grabbed.set(None);
            library::pull_out(id, window.convertPointToScreen(at));
        } else if (at.x - from.x).abs() > 6.0 {
            library::move_tab(id, strip.place(here.x));
        }
    }
}
