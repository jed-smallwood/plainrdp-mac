//! A session on all displays: a full-screen window on each, showing its part of
//! one big desktop.
//!
//! macOS takes a while over each window and does one thing at a time, so
//! `settle` does the next thing that's missing whenever the last is done.

use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSScreen, NSWindow, NSWindowStyleMask, NSWindowTabbingMode};
use objc2_foundation::{NSNumber, NSString, ns_string};

use super::super::view::DesktopView;
use super::super::{MainOnly, later, new_window, on_main, ui};
use super::{Delegate, Session, State, all, find, rect_center};
use crate::displays::{self, Screen};
use crate::ipc::Display;
use crate::profile::ScreenMode;

/// By then, macOS has given up on changing a window without saying so.
const PATIENCE: Duration = Duration::from_secs(5);

/// A window on another display than the session's own.
pub struct Other {
    pub display: u32,
    pub window: Retained<NSWindow>,
    /// The window doesn't keep it.
    _delegate: Retained<Delegate>,
    pub view: Retained<DesktopView>,
    /// On its way into full screen, or out of it.
    moving: bool,
    full: bool,
}

/// The number macOS gives a display while it's connected.
fn number(screen: &NSScreen) -> u32 {
    screen
        .deviceDescription()
        .objectForKey(ns_string!("NSScreenNumber"))
        .and_then(|n| n.downcast::<NSNumber>().ok())
        .map_or(0, |n| n.unsignedIntValue())
}

/// The displays, the one with the menu bar first.
fn screens(mtm: MainThreadMarker) -> Vec<(u32, Retained<NSScreen>)> {
    NSScreen::screens(mtm).iter().map(|s| (number(&s), s)).collect()
}

/// A display was connected, taken away or changed.
pub fn screens_changed() {
    for session in all() {
        session.skipped.borrow_mut().clear();
        session.settle();
    }
}

impl Session {
    /// Whether it's on all displays, or about to be.
    pub fn is_everywhere(&self) -> bool {
        self.everywhere.get()
    }

    /// Whether it can be on all displays. A desktop of a fixed size can't.
    pub fn can_be_everywhere(&self) -> bool {
        let p = self.profile.borrow();
        p.size.is_none()
            && (p.dynamic_resolution || p.screen == ScreenMode::AllMonitors)
            && screens(self.pane.mtm()).len() > 1
    }

    /// macOS has a setting without which only one display can be in full screen.
    pub(super) fn separate_spaces(&self) -> bool {
        NSScreen::screensHaveSeparateSpaces(self.pane.mtm())
    }

    /// For a session that opens on all displays. False if it has to do with one.
    pub(super) fn start_everywhere(&self) -> bool {
        let can = self.can_be_everywhere() && self.separate_spaces();
        self.everywhere.set(can);
        can
    }

    pub fn toggle_everywhere(&self) {
        if self.is_everywhere() {
            return self.leave_everywhere();
        }
        if !self.can_be_everywhere() {
            return;
        }
        if !self.start_everywhere() {
            return self.tell(
                "macOS Keeps Full Screen on One Display",
                "To use all displays, turn on “Displays have separate Spaces” in System Settings › Desktop & Dock, \
                 then log out and back in.",
            );
        }
        self.skipped.borrow_mut().clear();
        if self.is_in_tab() {
            self.move_to_window(None, true, true);
        } else {
            self.settle();
        }
    }

    pub(super) fn is_moving(&self) -> bool {
        self.moving.get() || self.others.borrow().iter().any(|o| o.moving)
    }

    /// The Mac's number of the display that its own window is on.
    pub(super) fn display(&self) -> u32 {
        self.window().screen().map_or(0, |s| number(&s))
    }

    /// Goes back to where it was.
    pub(super) fn leave_everywhere(&self) {
        self.everywhere.set(false);
        self.leaving.set(true);
        self.settle();
    }

    /// Does the next thing that it takes to be on the displays it should be on.
    pub(super) fn settle(&self) {
        let own = self.own.borrow().as_ref().map(|own| own.window.clone());
        let Some(own) = own.filter(|_| !self.is_moving()) else {
            return;
        };
        let mtm = self.pane.mtm();
        let everywhere = self.everywhere.get();
        let over = matches!(self.state(), State::Ended(_));
        let screens = screens(mtm);
        let mine = self.display();

        let (stay, go): (Vec<Other>, Vec<Other>) = self.others.take().into_iter().partition(|o| {
            everywhere && !over && o.full && o.display != mine && screens.iter().any(|(id, _)| *id == o.display)
        });
        *self.others.borrow_mut() = stay;
        close(go);

        if self.leaving.take() && self.full.get() || everywhere && !self.full.get() {
            return self.toggle_own(&own);
        }
        if everywhere && self.is_connected() {
            let next = screens.iter().find(|(id, _)| {
                *id != mine
                    && !self.skipped.borrow().contains(id)
                    && !self.others.borrow().iter().any(|o| o.display == *id)
            });
            if let Some((id, screen)) = next {
                return self.add_other(*id, screen);
            }
            // The last one added has the keyboard.
            if self.added.take() {
                self.show();
            }
        }
        self.resized();
    }

    /// Puts the session's own window in full screen, or takes it out.
    pub(super) fn toggle_own(&self, window: &NSWindow) {
        self.moving.set(true);
        self.watch();
        window.toggleFullScreen(None);
    }

    fn add_other(&self, display: u32, screen: &NSScreen) {
        let mtm = self.pane.mtm();
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        let size = objc2_foundation::NSSize::new(800.0, 500.0);
        let window = new_window(mtm, size, style);
        window.setRestorable(false);
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        window.setTitle(&NSString::from_str(&self.name()));
        // It goes full screen on the display that it's on.
        window.setFrame_display(rect_center(screen.visibleFrame(), window.frame().size), false);
        let delegate = Delegate::new(mtm, self.id, Some(display));
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        let content = window.contentView().expect("a window has a content view");
        let view = DesktopView::new(mtm, content.bounds());
        view.join(&self.view);
        ui::fill(&content, &view, (0.0, 0.0));
        self.others.borrow_mut().push(Other {
            display,
            window: window.clone(),
            _delegate: delegate,
            view: view.clone(),
            moving: true,
            full: false,
        });
        self.added.set(true);
        self.draw();
        window.makeKeyAndOrderFront(None);
        window.makeFirstResponder(Some(&view));
        self.watch();
        window.toggleFullScreen(None);
    }

    /// If macOS never says what became of a window, goes by what it looks like.
    fn watch(&self) {
        let count = self.moves.get().wrapping_add(1);
        self.moves.set(count);
        let id = self.id;
        later(PATIENCE, move || {
            let Some(session) = find(id).filter(|s| s.moves.get() == count) else {
                return;
            };
            let is_full = |w: &NSWindow| w.styleMask().contains(NSWindowStyleMask::FullScreen);
            if session.moving.get() {
                let full = session.own.borrow().as_ref().is_some_and(|own| is_full(&own.window));
                eprintln!("plainrdp: no word about full screen; it's {full}");
                session.moved(None, full);
            }
            let stuck: Vec<(u32, bool)> = session
                .others
                .borrow()
                .iter()
                .filter(|o| o.moving)
                .map(|o| (o.display, is_full(&o.window)))
                .collect();
            for (display, full) in stuck {
                eprintln!("plainrdp: no word about full screen on another display; it's {full}");
                session.moved(Some(display), full);
            }
        });
    }

    /// A window starts to go into full screen, or out of it.
    pub(super) fn moves(&self, display: Option<u32>) {
        match display {
            None => self.moving.set(true),
            Some(display) => {
                if let Some(other) = self.others.borrow_mut().iter_mut().find(|o| o.display == display) {
                    other.moving = true;
                }
            }
        }
    }

    /// It's done, and the window is in full screen or not.
    pub(super) fn moved(&self, display: Option<u32>, full: bool) {
        match display {
            None => {
                self.moving.set(false);
                self.full.set(full);
                if !full {
                    // The user left, or macOS wouldn't.
                    self.everywhere.set(false);
                }
            }
            Some(display) => {
                let mut was_full = false;
                if let Some(other) = self.others.borrow_mut().iter_mut().find(|o| o.display == display) {
                    was_full = other.full;
                    (other.moving, other.full) = (false, full);
                }
                if was_full && !full {
                    self.everywhere.set(false);
                    self.leaving.set(true);
                } else if !full {
                    self.skipped.borrow_mut().push(display);
                }
            }
        }
        self.settle();
    }

    pub(super) fn close_others(&self) {
        close(self.others.take());
    }

    /// All its views.
    pub(super) fn views(&self) -> Vec<Retained<DesktopView>> {
        let others = self.others.borrow();
        let others = others.iter().map(|o| o.view.clone());
        std::iter::once(self.view.clone()).chain(others).collect()
    }

    /// The windows on other displays.
    pub(super) fn other_windows(&self) -> Vec<Retained<NSWindow>> {
        self.others.borrow().iter().map(|o| o.window.clone()).collect()
    }

    /// Where the desktop should be, and on which display each part is shown. It's
    /// for all of them from the start, so that it changes only once.
    pub(super) fn wanted(&self) -> Vec<(Display, u32)> {
        let mine = self.display();
        if !self.everywhere.get() {
            let size = self.view.convertSizeToBacking(self.view.bounds().size);
            let display = displays::display((size.width, size.height), self.window().backingScaleFactor());
            return vec![(display, mine)];
        }
        let others = self.others.borrow();
        let (ids, screens): (Vec<u32>, Vec<Screen>) = screens(self.pane.mtm())
            .iter()
            .map(|(id, screen)| {
                let view = if *id == mine {
                    self.full.get().then_some(&self.view)
                } else {
                    others.iter().find(|o| o.display == *id && o.full).map(|o| &o.view)
                };
                let frame = screen.frame();
                let size = match view {
                    Some(view) => view.convertSizeToBacking(view.bounds().size),
                    // What full screen leaves: nothing goes beside the camera.
                    None => {
                        let mut room = frame.size;
                        room.height -= screen.safeAreaInsets().top;
                        screen
                            .convertRectToBacking(objc2_foundation::NSRect::new(frame.origin, room))
                            .size
                    }
                };
                let place = Screen {
                    x: frame.origin.x,
                    // macOS counts from the bottom.
                    y: -(frame.origin.y + frame.size.height),
                    width: frame.size.width,
                    height: frame.size.height,
                    pixels: (size.width, size.height),
                    scale: screen.backingScaleFactor(),
                };
                (*id, place)
            })
            .unzip();
        displays::arrange(&screens).into_iter().zip(ids).collect()
    }
}

/// AppKit may still be using the windows.
fn close(others: Vec<Other>) {
    if others.is_empty() {
        return;
    }
    for other in &others {
        other.window.setDelegate(None);
        other.window.close();
    }
    let kept = MainOnly::new(others);
    on_main(move || drop(kept.take()));
}
