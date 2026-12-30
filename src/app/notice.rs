//! A line of text over the bottom of a session, which goes away by itself.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use objc2::MainThreadOnly;
use objc2::rc::Retained;
use objc2_app_kit::{NSColor, NSView, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindow};

use super::{later, ui, window};

#[derive(Default)]
pub struct Notice {
    shown: RefCell<Option<(String, Retained<NSView>)>>,
    /// Counts them, to take away the right one.
    count: Cell<u32>,
}

impl Notice {
    /// With details, there's a button to read them. `id` is the session's.
    pub fn show(&self, id: u32, on: &NSWindow, text: &str, details: Option<String>) {
        // Git can use a key many times over: say it once while it's on screen.
        if self.shown.borrow().as_ref().is_some_and(|(t, _)| t == text) {
            return;
        }
        self.hide();
        let Some(content) = on.contentView() else { return };
        let mtm = on.mtm();
        let label = ui::label(mtm, text);
        label.setTextColor(Some(&NSColor::labelColor()));
        let mut views: Vec<Retained<NSView>> = vec![Retained::into_super(Retained::into_super(label))];
        let seconds = if details.is_some() { 12 } else { 6 };
        if let Some(details) = details {
            let why = ui::button(mtm, "Why?", move || {
                if let Some(session) = window::find(id) {
                    ui::tell(mtm, Some(session.window()), "SSH Keys Aren’t Shared", &details);
                }
            });
            views.push(Retained::into_super(Retained::into_super(why)));
        }
        let views: Vec<&NSView> = views.iter().map(|v| &**v).collect();
        let row = ui::stack(mtm, false, 12.0, &views);
        let back = NSVisualEffectView::new(mtm);
        back.setMaterial(NSVisualEffectMaterial::HUDWindow);
        back.setState(NSVisualEffectState::Active);
        back.setWantsLayer(true);
        if let Some(layer) = back.layer() {
            layer.setCornerRadius(10.0);
            layer.setMasksToBounds(true);
        }
        ui::fill(&back, &row, (16.0, 10.0));
        back.setTranslatesAutoresizingMaskIntoConstraints(false);
        content.addSubview(&back);
        for constraint in [
            back.centerXAnchor().constraintEqualToAnchor(&content.centerXAnchor()),
            back.bottomAnchor()
                .constraintEqualToAnchor_constant(&content.bottomAnchor(), -24.0),
            back.widthAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&content.widthAnchor(), -40.0),
        ] {
            constraint.setActive(true);
        }
        *self.shown.borrow_mut() = Some((text.to_string(), Retained::into_super(back)));

        let count = self.count.get().wrapping_add(1);
        self.count.set(count);
        later(Duration::from_secs(seconds), move || {
            if let Some(session) = window::find(id).filter(|s| s.notices.count.get() == count) {
                session.notices.hide();
            }
        });
    }

    pub fn hide(&self) {
        if let Some((_, view)) = self.shown.take() {
            view.removeFromSuperview();
        }
    }
}
