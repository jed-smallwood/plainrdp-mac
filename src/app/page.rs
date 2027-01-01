//! A connection's page: its face, how it's doing and what can be done about it.
//! It's shown where its desktop would be.

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBox, NSBoxType, NSButton, NSColor, NSFont, NSImage, NSImageView, NSLayoutAttribute, NSProgressIndicator,
    NSProgressIndicatorStyle, NSStackView, NSTextAlignment, NSTextField, NSTitlePosition, NSView,
};

use super::ui;

const FACE: f64 = 72.0;

/// What a button says and does.
pub type Choice = (&'static str, Box<dyn Fn()>);

pub struct Page {
    pub view: Retained<NSBox>,
    face: Retained<NSImageView>,
    title: Retained<NSTextField>,
    message: Retained<NSTextField>,
    spinner: Retained<NSProgressIndicator>,
    buttons: Retained<NSStackView>,
}

impl Page {
    pub fn new(mtm: MainThreadMarker) -> Self {
        // A box, because its colour follows light and dark by itself.
        let view = NSBox::new(mtm);
        view.setBoxType(NSBoxType::Custom);
        view.setTitlePosition(NSTitlePosition::NoTitle);
        view.setBorderWidth(0.0);
        view.setFillColor(&NSColor::windowBackgroundColor());

        let face = ui::image_view(mtm, &NSImage::new(), FACE);
        let title = ui::label(mtm, "");
        title.setFont(Some(&NSFont::boldSystemFontOfSize(20.0)));
        let message = NSTextField::wrappingLabelWithString(&ui::text(""), mtm);
        message.setTextColor(Some(&NSColor::secondaryLabelColor()));
        message.setAlignment(NSTextAlignment::Center);
        message.setPreferredMaxLayoutWidth(420.0);
        let spinner = NSProgressIndicator::new(mtm);
        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setDisplayedWhenStopped(false);
        ui::size(&spinner, Some(24.0), Some(24.0));
        let buttons = ui::stack(mtm, false, 8.0, &[]);

        let stack = ui::stack(mtm, true, 12.0, &[&face, &title, &message, &spinner, &buttons]);
        stack.setAlignment(NSLayoutAttribute::CenterX);
        stack.setTranslatesAutoresizingMaskIntoConstraints(false);
        let inside = view.contentView().expect("a box has a content view");
        inside.addSubview(&stack);
        for constraint in [
            stack.centerXAnchor().constraintEqualToAnchor(&inside.centerXAnchor()),
            stack.centerYAnchor().constraintEqualToAnchor(&inside.centerYAnchor()),
        ] {
            constraint.setActive(true);
        }
        Self {
            view,
            face,
            title,
            message,
            spinner,
            buttons,
        }
    }

    /// The first button is the likely one, unless it's busy.
    pub fn show(&self, face: &NSImage, title: &str, message: &str, busy: bool, choices: Vec<Choice>) {
        let mtm = self.view.mtm();
        self.face.setImage(Some(face));
        self.title.setStringValue(&ui::text(title));
        self.message.setStringValue(&ui::text(message));
        self.message.setHidden(message.is_empty());
        self.spinner.setHidden(!busy);
        unsafe {
            if busy {
                self.spinner.startAnimation(None);
            } else {
                self.spinner.stopAnimation(None);
            }
        }
        for old in self.buttons.arrangedSubviews().iter() {
            old.removeFromSuperview();
        }
        for (i, (name, run)) in choices.into_iter().enumerate() {
            // Its own button may be what's changing the page.
            let run = std::rc::Rc::new(run);
            let button: Retained<NSButton> = ui::button(mtm, name, move || {
                let run = super::MainOnly::new(run.clone());
                super::on_main(move || run.take()());
            });
            if i == 0 && !busy {
                button.setBezelColor(Some(&NSColor::controlAccentColor()));
            }
            self.buttons.addArrangedSubview(&button);
        }
        self.view.setHidden(false);
    }

    pub fn hide(&self) {
        unsafe { self.spinner.stopAnimation(None) };
        self.view.setHidden(true);
    }

    pub fn view(&self) -> &NSView {
        &self.view
    }
}
