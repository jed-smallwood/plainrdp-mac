//! The view that shows a remote desktop and takes the keyboard and mouse.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSCursor, NSEvent, NSEventModifierFlags, NSImage, NSMenuItem,
    NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_core_foundation::{CFData, CFRetained};
use objc2_core_graphics::{
    CGBitmapInfo, CGColor, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, ns_string};
use objc2_quartz_core::{CALayer, CATransaction, kCAGravityResizeAspect};

use super::window::{Session, State};
use crate::displays::Area;
use crate::frame::Reader;
use crate::ipc::ToSession;
use crate::keys::{self, Key, Keyboard};

// RDP's pointer flags.
const MOVE: u16 = 0x0800;
const DOWN: u16 = 0x8000;
const LEFT: u16 = 0x1000;
const RIGHT: u16 = 0x2000;
const MIDDLE: u16 = 0x4000;
const WHEEL: u16 = 0x0200;
const HWHEEL: u16 = 0x0400;
const WHEEL_NEGATIVE: u16 = 0x0100;
/// Buttons 4 and 5, which go in another kind of message.
const BACK: u16 = 0x0001;
const FORWARD: u16 = 0x0002;

/// The Mac's codes for some keys.
const RETURN: u16 = 0x24;
const TAB: u16 = 0x30;
const SYNC_NUM_LOCK: u32 = 2;
const SYNC_CAPS_LOCK: u32 = 4;

/// A notch of a mouse wheel, in RDP.
const NOTCH: f64 = 120.0;
/// What a point of trackpad scrolling is worth.
const PER_POINT: f64 = 4.0;

/// What the user is doing, which goes on from one display to the next.
#[derive(Default)]
struct Hands {
    keyboard: RefCell<Keyboard>,
    /// Parts of a wheel step not sent yet.
    scrolled: Cell<(f64, f64)>,
    /// The left button is down as the right one.
    left_is_right: Cell<bool>,
    caps_lock: Cell<bool>,
}

#[derive(Default)]
pub struct Ivars {
    session: RefCell<Weak<Session>>,
    /// Shared by the session's views.
    hands: RefCell<Rc<Hands>>,
    /// The part of the desktop that's here.
    part: Cell<Area>,
    cursor: RefCell<Option<Retained<NSCursor>>>,
    tracking: RefCell<Option<Retained<NSTrackingArea>>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PlainRDPDesktopView"]
    #[ivars = Ivars]
    pub struct DesktopView;

    unsafe impl NSObjectProtocol for DesktopView {}

    /// What NSView and NSResponder ask for.
    impl DesktopView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        /// The keyboard goes elsewhere in the window.
        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            self.release_all();
            unsafe { msg_send![super(self), resignFirstResponder] }
        }

        /// On all displays, a click in any window is for the desktop.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool {
            self.session().is_some_and(|s| s.is_everywhere())
        }

        /// Counts from the top, as the desktop does.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.reset_cursor();
            if let Some(session) = self.session() {
                session.resized();
            }
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            if self.ivars().tracking.borrow().is_some() {
                return;
            }
            // It follows the visible part of the view by itself.
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    NSRect::ZERO,
                    NSTrackingAreaOptions::MouseMoved
                        | NSTrackingAreaOptions::ActiveInActiveApp
                        | NSTrackingAreaOptions::InVisibleRect,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *self.ivars().tracking.borrow_mut() = Some(area);
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            if let Some(cursor) = &*self.ivars().cursor.borrow() {
                self.addCursorRect_cursor(self.bounds(), cursor);
            }
        }

        /// Shortcuts come here before the menus see them.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            self.shortcut(event)
        }

        #[unsafe(method(keyDown:))]
        fn on_key_down(&self, event: &NSEvent) {
            self.key_down(event);
        }

        #[unsafe(method(keyUp:))]
        fn on_key_up(&self, event: &NSEvent) {
            let keys = self.hands().keyboard.borrow_mut().key_up(on_ansi(event.keyCode()));
            self.send_keys(keys);
        }

        #[unsafe(method(flagsChanged:))]
        fn on_flags_changed(&self, event: &NSEvent) {
            let flags = event.modifierFlags();
            let keys = self.hands().keyboard.borrow_mut().modifiers(flags.0 as u64);
            self.send_keys(keys);
            if flags.contains(NSEventModifierFlags::CapsLock) != self.hands().caps_lock.get() {
                self.sync_locks();
            }
        }

        #[unsafe(method(mouseDown:))]
        fn on_mouse_down(&self, event: &NSEvent) {
            let (keys, right) = self
                .hands()
                .keyboard
                .borrow_mut()
                .before_click(event.modifierFlags().0 as u64);
            self.send_keys(keys);
            self.hands().left_is_right.set(right);
            self.mouse(event, DOWN | if right { RIGHT } else { LEFT }, false);
        }

        #[unsafe(method(mouseUp:))]
        fn on_mouse_up(&self, event: &NSEvent) {
            let right = self.hands().left_is_right.take();
            self.mouse(event, if right { RIGHT } else { LEFT }, false);
            let keys = self
                .hands()
                .keyboard
                .borrow_mut()
                .after_click(event.modifierFlags().0 as u64);
            self.send_keys(keys);
        }

        #[unsafe(method(rightMouseDown:))]
        fn on_right_mouse_down(&self, event: &NSEvent) {
            self.mouse(event, DOWN | RIGHT, false);
        }

        #[unsafe(method(rightMouseUp:))]
        fn on_right_mouse_up(&self, event: &NSEvent) {
            self.mouse(event, RIGHT, false);
        }

        #[unsafe(method(otherMouseDown:))]
        fn on_other_mouse_down(&self, event: &NSEvent) {
            self.other_button(event, DOWN);
        }

        #[unsafe(method(otherMouseUp:))]
        fn on_other_mouse_up(&self, event: &NSEvent) {
            self.other_button(event, 0);
        }

        #[unsafe(method(mouseMoved:))]
        fn on_mouse_moved(&self, event: &NSEvent) {
            if self.takes_mouse() {
                self.mouse(event, MOVE, false);
            }
        }

        #[unsafe(method(mouseDragged:))]
        fn on_mouse_dragged(&self, event: &NSEvent) {
            self.mouse(event, MOVE, false);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn on_right_mouse_dragged(&self, event: &NSEvent) {
            self.mouse(event, MOVE, false);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn on_other_mouse_dragged(&self, event: &NSEvent) {
            self.mouse(event, MOVE, false);
        }

        #[unsafe(method(scrollWheel:))]
        fn on_scroll_wheel(&self, event: &NSEvent) {
            let (dx, dy) = (event.scrollingDeltaX(), event.scrollingDeltaY());
            let units = |d: f64| match d {
                0.0 => 0.0,
                d if event.hasPreciseScrollingDeltas() => d * PER_POINT,
                // The Mac speeds up a wheel, and starts below one line.
                d => d.signum() * d.abs().clamp(1.0, 5.0).round() * NOTCH,
            };
            // To the right is positive in RDP, and negative here.
            self.scroll(event, -units(dx), units(dy));
        }
    }

    /// The Session menu.
    impl DesktopView {
        #[unsafe(method(sendCtrlAltDel:))]
        fn send_ctrl_alt_del(&self, _: Option<&AnyObject>) {
            let keys = self.hands().keyboard.borrow_mut().ctrl_alt_del();
            self.send_keys(keys);
        }

        #[unsafe(method(pressWindowsKey:))]
        fn press_windows_key(&self, _: Option<&AnyObject>) {
            let keys = self.hands().keyboard.borrow_mut().windows_key();
            self.send_keys(keys);
        }

        #[unsafe(method(typeDesktopLogin:))]
        fn type_desktop_login(&self, _: Option<&AnyObject>) {
            if let Some(session) = self.session() {
                session.type_desktop_login();
            }
        }

        /// Before the window gets it, so that it's only the desktop.
        #[unsafe(method(toggleFullScreen:))]
        fn toggle_full_screen(&self, _: Option<&AnyObject>) {
            if let Some(session) = self.session() {
                session.toggle_full_screen();
            }
        }

        #[unsafe(method(toggleAllDisplays:))]
        fn toggle_all_displays(&self, _: Option<&AnyObject>) {
            if let Some(session) = self.session() {
                session.toggle_everywhere();
            }
        }

        /// To a window of its own, or back.
        #[unsafe(method(moveSession:))]
        fn move_session(&self, _: Option<&AnyObject>) {
            let Some(session) = self.session() else { return };
            if session.is_in_tab() {
                session.move_to_window(None, false, true);
            } else {
                session.move_to_tab();
            }
        }

        #[unsafe(method(reconnectSession:))]
        fn reconnect_session(&self, _: Option<&AnyObject>) {
            if let Some(session) = self.session() {
                session.reconnect();
            }
        }

        #[unsafe(method(disconnectSession:))]
        fn disconnect_session(&self, _: Option<&AnyObject>) {
            if let Some(session) = self.session() {
                session.close();
            }
        }

        #[unsafe(method(showSessionLog:))]
        fn show_session_log(&self, _: Option<&AnyObject>) {
            if let Some(session) = self.session() {
                super::window::show_log(&session.name());
            }
        }

        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            self.offers(item)
        }
    }
);

impl DesktopView {
    pub fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        let layer = CALayer::new();
        layer.setContentsGravity(unsafe { kCAGravityResizeAspect });
        layer.setBackgroundColor(Some(&CGColor::new_generic_gray(0.0, 1.0)));
        // In this order, the layer is ours, and AppKit doesn't draw in it.
        this.setLayer(Some(&layer));
        this.setWantsLayer(true);
        this
    }

    pub fn set_session(&self, session: &Rc<Session>) {
        *self.ivars().session.borrow_mut() = Rc::downgrade(session);
    }

    /// Shows another part of the same session as a view.
    pub fn join(&self, other: &Self) {
        *self.ivars().session.borrow_mut() = other.ivars().session.borrow().clone();
        *self.ivars().hands.borrow_mut() = other.hands();
        *self.ivars().cursor.borrow_mut() = other.ivars().cursor.borrow().clone();
    }

    fn hands(&self) -> Rc<Hands> {
        self.ivars().hands.borrow().clone()
    }

    fn session(&self) -> Option<Rc<Session>> {
        self.ivars().session.borrow().upgrade()
    }

    fn has_keyboard(&self) -> bool {
        let first = self.window().and_then(|w| w.firstResponder());
        first.is_some_and(|f| std::ptr::eq(Retained::as_ptr(&f).cast::<Self>(), self))
            && self.session().is_some_and(|s| s.is_connected())
    }

    /// Whether a menu item does something now.
    fn offers(&self, item: &NSMenuItem) -> bool {
        let Some(session) = self.session() else { return false };
        match item.action() {
            Some(a) if a == sel!(typeDesktopLogin:) => session.is_connected() && session.has_desktop_login(),
            Some(a) if a == sel!(moveSession:) => {
                item.setTitle(if session.is_in_tab() {
                    ns_string!("Move to New Window")
                } else {
                    ns_string!("Move to Main Window")
                });
                true
            }
            Some(a) if a == sel!(toggleAllDisplays:) => {
                let on = session.is_everywhere();
                item.setState(if on {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                on || session.can_be_everywhere()
            }
            Some(a) if a == sel!(sendCtrlAltDel:) || a == sel!(pressWindowsKey:) => session.is_connected(),
            _ => true,
        }
    }

    // -- Picture ---------------------------------------------------------------

    /// Shows a part of the desktop, or nothing.
    pub fn show(&self, picture: Option<(&CGImage, Area)>) {
        let part = picture.map_or(Area::default(), |(_, part)| part);
        if self.ivars().part.replace(part) != part {
            self.reset_cursor();
        }
        let image = picture.and_then(|(image, part)| {
            let (x, y) = (part.x as f64, part.y as f64);
            let size = NSSize::new(part.width as f64, part.height as f64);
            // It shares the pixels of the whole one.
            CGImage::with_image_in_rect(Some(image), NSRect::new(NSPoint::new(x, y), size))
        });
        let Some(layer) = self.layer() else { return };
        // Without the fade between one picture and the next.
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let contents: Option<&AnyObject> = image.as_ref().map(|i| (**i).as_ref());
        unsafe { layer.setContents(contents) };
        CATransaction::commit();
    }

    /// Where the desktop is in the view, and how many points a pixel takes.
    fn placement(&self) -> Option<(NSPoint, f64)> {
        let Area {
            width: w, height: h, ..
        } = self.ivars().part.get();
        let size = self.bounds().size;
        if w == 0 || h == 0 || size.width <= 0.0 || size.height <= 0.0 {
            return None;
        }
        let (w, h) = (w as f64, h as f64);
        let scale = (size.width / w).min(size.height / h);
        Some((
            NSPoint::new((size.width - w * scale) / 2.0, (size.height - h * scale) / 2.0),
            scale,
        ))
    }

    // -- Pointer ---------------------------------------------------------------

    /// None is the usual arrow. The shape is BGRA, not premultiplied.
    pub fn set_pointer(&self, shape: Option<&(u32, u32, u32, u32, Vec<u8>)>) {
        let scale = self.placement().map_or(1.0, |(_, scale)| scale);
        let cursor = shape.and_then(|&(width, height, x, y, ref pixels)| {
            let alpha = CGBitmapInfo(CGImageAlphaInfo::First.0 | CGImageByteOrderInfo::Order32Little.0);
            let image = make_image(pixels, width, height, width * 4, alpha)?;
            let size = NSSize::new(width as f64 * scale, height as f64 * scale);
            let image = NSImage::initWithCGImage_size(NSImage::alloc(), &image, size);
            let spot = NSPoint::new(x.min(width - 1) as f64 * scale, y.min(height - 1) as f64 * scale);
            Some(NSCursor::initWithImage_hotSpot(NSCursor::alloc(), &image, spot))
        });
        *self.ivars().cursor.borrow_mut() = cursor;
        self.reset_cursor();
    }

    fn reset_cursor(&self) {
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
        }
    }

    // -- Input -----------------------------------------------------------------

    fn send(&self, msg: &ToSession) {
        if let Some(session) = self.session() {
            session.input(msg);
        }
    }

    fn send_keys(&self, keys: Vec<Key>) {
        for Key { code, down, repeat } in keys {
            self.send(&ToSession::Key { code, down, repeat });
        }
    }

    /// Whether it was for the session.
    fn shortcut(&self, event: &NSEvent) -> bool {
        let flags = event.modifierFlags();
        // Ctrl+Tab would go to the window's next tab, but apps there use it too.
        // Shift+Cmd+] is still the Mac's.
        let control_tab = event.keyCode() == TAB && flags.contains(NSEventModifierFlags::Control);
        if !(flags.contains(NSEventModifierFlags::Command) || control_tab) || !self.has_keyboard() {
            return false;
        }
        let key = event
            .charactersIgnoringModifiers()
            .map(|s| s.to_string())
            .unwrap_or_default();
        if keys::is_reserved(&key, flags.0 as u64) {
            return false;
        }
        self.key_down(event);
        true
    }

    fn key_down(&self, event: &NSEvent) {
        // The page over the desktop has a button for it.
        if event.keyCode() == RETURN
            && let Some(session) = self.session()
            && matches!(session.state(), State::Ended(_))
        {
            return session.reconnect();
        }
        let flags = event.modifierFlags().0 as u64;
        let keys = self
            .hands()
            .keyboard
            .borrow_mut()
            .key_down(on_ansi(event.keyCode()), event.isARepeat(), flags);
        self.send_keys(keys);
    }

    /// Lets go of every key, so that none sticks while the user is elsewhere.
    pub fn release_all(&self) {
        let keys = self.hands().keyboard.borrow_mut().release_all();
        self.send_keys(keys);
    }

    /// Mac keypads have no Num Lock: they always type digits.
    pub fn sync_locks(&self) {
        let caps = NSEvent::modifierFlags_class().contains(NSEventModifierFlags::CapsLock);
        self.hands().caps_lock.set(caps);
        self.send(&ToSession::Locks {
            flags: SYNC_NUM_LOCK | if caps { SYNC_CAPS_LOCK } else { 0 },
        });
    }

    /// Whether moving the mouse here is for the session. Its windows on other
    /// displays take the keyboard along with the mouse, as they're one desktop.
    fn takes_mouse(&self) -> bool {
        let Some(window) = self.window() else { return false };
        if window.isKeyWindow() {
            return true;
        }
        let takes = self.session().is_some_and(|s| s.is_everywhere() && s.is_in_front());
        if takes {
            window.makeKeyWindow();
        }
        takes
    }

    fn mouse(&self, event: &NSEvent, flags: u16, ext: bool) {
        let (Some(session), Some(window)) = (self.session(), self.window()) else {
            return;
        };
        let at = window.convertPointToScreen(event.locationInWindow());
        // While a button is down, macOS stays with the view where that began.
        let view = if session.is_everywhere() {
            session.view_at(at)
        } else {
            None
        };
        let spot = view.and_then(|v| v.spot(at)).or_else(|| self.spot(at));
        if let Some((x, y)) = spot {
            self.send(&ToSession::Mouse { flags, x, y, ext });
        }
    }

    /// Where a point on the screen is on the desktop.
    fn spot(&self, at: NSPoint) -> Option<(u16, u16)> {
        let (origin, scale) = self.placement()?;
        let part = self.ivars().part.get();
        let at = self.convertPoint_fromView(self.window()?.convertPointFromScreen(at), None);
        let on = |v: f64, start: u32, size: u32| {
            let v = (v / scale).clamp(0.0, (size - 1) as f64) as u32;
            (start + v).min(u16::MAX as u32) as u16
        };
        Some((
            on(at.x - origin.x, part.x, part.width),
            on(at.y - origin.y, part.y, part.height),
        ))
    }

    fn other_button(&self, event: &NSEvent, down: u16) {
        match event.buttonNumber() {
            2 => self.mouse(event, down | MIDDLE, false),
            3 => self.mouse(event, down | BACK, true),
            4 => self.mouse(event, down | FORWARD, true),
            _ => {}
        }
    }

    /// In wheel units: up and to the right are positive.
    fn scroll(&self, event: &NSEvent, dx: f64, dy: f64) {
        let (x, y) = self.hands().scrolled.get();
        let (mut x, mut y) = (x + dx, y + dy);
        for (left, wheel) in [(&mut y, WHEEL), (&mut x, HWHEEL)] {
            while left.abs() >= 1.0 {
                // A message has 8 bits for it, as two's complement.
                let step = left.abs().min(255.0).floor();
                let flags = if *left > 0.0 {
                    wheel | step as u16
                } else {
                    wheel | WHEEL_NEGATIVE | (0x100 - step as u16)
                };
                self.mouse(event, flags, false);
                *left -= step * left.signum();
            }
        }
        self.hands().scrolled.set((x, y));
    }
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn LMGetKbdType() -> u8;
    fn KBGetLayoutType(keyboard: i16) -> u32;
}

/// European keyboards report the key left of 1 and the one left of Z the other
/// way round from what Windows expects.
fn on_ansi(code: u16) -> u16 {
    const SECTION: u16 = 0x0A;
    const GRAVE: u16 = 0x32;
    let iso = || unsafe { KBGetLayoutType(LMGetKbdType() as i16) } == u32::from_be_bytes(*b"ISO ");
    match code {
        SECTION if iso() => GRAVE,
        GRAVE if iso() => SECTION,
        code => code,
    }
}

pub fn image(picture: &Reader) -> Option<CFRetained<CGImage>> {
    let (ptr, len) = picture.raw();
    // SAFETY: it's mapped for that long. The session may draw meanwhile, so
    // it's only copied: the worst is a picture with half of a change in it.
    let data = unsafe { CFData::new(None, ptr, len as isize) }?;
    let info = CGBitmapInfo(CGImageAlphaInfo::NoneSkipFirst.0 | CGImageByteOrderInfo::Order32Little.0);
    image_of(&data, picture.width, picture.height, picture.stride, info)
}

fn make_image(pixels: &[u8], width: u32, height: u32, stride: u32, info: CGBitmapInfo) -> Option<CFRetained<CGImage>> {
    let data = unsafe { CFData::new(None, pixels.as_ptr(), pixels.len() as isize) }?;
    image_of(&data, width, height, stride, info)
}

fn image_of(data: &CFData, width: u32, height: u32, stride: u32, info: CGBitmapInfo) -> Option<CFRetained<CGImage>> {
    let provider = CGDataProvider::with_cf_data(Some(data))?;
    let space = CGColorSpace::new_device_rgb()?;
    unsafe {
        CGImage::new(
            width as usize,
            height as usize,
            8,
            32,
            stride as usize,
            Some(&space),
            info,
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}
