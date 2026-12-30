//! The questions a session asks, as sheets on its window.

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSAlertStyle, NSButton, NSControlStateValueOn,
    NSModalResponse, NSSecureTextField, NSTextField, NSView, NSWindow,
};
use objc2_foundation::{NSString, ns_string};

use super::rect;
use crate::ipc::Cert;

/// Shows an alert, and returns its window so that it can be taken away.
fn show(alert: &NSAlert, window: &NSWindow, done: impl Fn(NSModalResponse) + 'static) -> Retained<NSWindow> {
    alert.beginSheetModalForWindow_completionHandler(window, Some(&RcBlock::new(done)));
    alert.window()
}

/// `done` gets 1 to accept and remember, 2 to accept once, 0 to refuse.
pub fn certificate(
    mtm: MainThreadMarker,
    window: &NSWindow,
    cert: &Cert,
    done: impl Fn(u32) + 'static,
) -> Retained<NSWindow> {
    let alert = NSAlert::new(mtm);
    let host = &cert.host;
    let (title, mut text) = if cert.changed {
        alert.setAlertStyle(NSAlertStyle::Critical);
        (
            format!("The certificate of “{host}” has changed"),
            "This can mean that someone is listening in. Only connect if you know why it changed.".to_string(),
        )
    } else {
        (
            format!("Connect to “{host}”?"),
            "PlainRDP hasn’t seen this computer’s certificate before. Check it if you can, then connect.".to_string(),
        )
    };
    if cert.mismatch {
        text += &format!("\n\nThe certificate is for another name: {}.", cert.common_name);
    }
    text += &format!("\n\nIssued by: {}\nFingerprint: {}", cert.issuer, cert.fingerprint);
    if cert.changed {
        text += &format!("\nBefore: {}", cert.old_fingerprint);
    }
    alert.setMessageText(&NSString::from_str(&title));
    alert.setInformativeText(&NSString::from_str(&text));
    if cert.changed {
        // Return mustn't connect.
        let cancel = alert.addButtonWithTitle(ns_string!("Cancel"));
        cancel.setKeyEquivalent(ns_string!("\r"));
        alert.addButtonWithTitle(ns_string!("Trust the New Certificate"));
        show(&alert, window, move |answer| {
            done((answer == NSAlertSecondButtonReturn) as u32)
        })
    } else {
        alert.addButtonWithTitle(ns_string!("Connect"));
        alert.addButtonWithTitle(ns_string!("Connect Once"));
        alert.addButtonWithTitle(ns_string!("Cancel"));
        show(&alert, window, move |answer| {
            done(match answer {
                a if a == NSAlertFirstButtonReturn => 1,
                a if a == NSAlertSecondButtonReturn => 2,
                _ => 0,
            })
        })
    }
}

/// Asks something that Return shouldn't agree to.
pub fn confirm(
    window: &NSWindow,
    title: &str,
    text: &str,
    yes: &str,
    no: &str,
    done: impl Fn(bool) + 'static,
) -> Retained<NSWindow> {
    let alert = NSAlert::new(window.mtm());
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(text));
    let no = alert.addButtonWithTitle(&NSString::from_str(no));
    no.setKeyEquivalent(ns_string!("\r"));
    alert.addButtonWithTitle(&NSString::from_str(yes));
    show(&alert, window, move |answer| done(answer == NSAlertSecondButtonReturn))
}

/// Asks for a password or the like. `done` gets it, and whether to remember it, or
/// None if cancelled.
pub fn secret(
    window: &NSWindow,
    title: &str,
    text: &str,
    can_remember: bool,
    done: impl Fn(Option<(String, bool)>) + 'static,
) -> Retained<NSWindow> {
    let mtm = window.mtm();
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(text));
    alert.addButtonWithTitle(ns_string!("Sign In"));
    alert.addButtonWithTitle(ns_string!("Cancel"));
    let field = NSSecureTextField::new(mtm);
    field.setPlaceholderString(Some(if can_remember {
        ns_string!("Password")
    } else {
        ns_string!("Answer")
    }));
    let below = if can_remember { 26.0 } else { 0.0 };
    field.setFrame(rect(0.0, below, 260.0, 24.0));
    let remember = unsafe {
        NSButton::checkboxWithTitle_target_action(ns_string!("Remember password in my keychain"), None, None, mtm)
    };
    remember.setFrame(rect(0.0, 0.0, 260.0, 18.0));
    let fields = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, 260.0, below + 24.0));
    if can_remember {
        fields.addSubview(&remember);
    }
    fields.addSubview(&field);
    alert.setAccessoryView(Some(&fields));
    alert.layout();
    alert.window().setInitialFirstResponder(Some(&field));
    show(&alert, window, move |answer| {
        let ok = answer == NSAlertFirstButtonReturn;
        done(ok.then(|| {
            (
                field.stringValue().to_string(),
                remember.state() == NSControlStateValueOn,
            )
        }));
        field.setStringValue(ns_string!(""));
    })
}

pub struct SignIn {
    pub username: String,
    pub password: String,
    /// Keep the password in the keychain if it's right.
    pub remember: bool,
}

/// `done` gets None if cancelled.
pub fn sign_in(
    mtm: MainThreadMarker,
    window: &NSWindow,
    name: &str,
    username: &str,
    wrong: bool,
    done: impl Fn(Option<SignIn>) + 'static,
) -> Retained<NSWindow> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&format!("Sign in to “{name}”")));
    alert.setInformativeText(if wrong {
        ns_string!("The user name or password wasn’t right. Try again.")
    } else {
        ns_string!("Use DOMAIN\\name for a domain account.")
    });
    alert.addButtonWithTitle(ns_string!("Sign In"));
    alert.addButtonWithTitle(ns_string!("Cancel"));

    let name = NSTextField::textFieldWithString(&NSString::from_str(username), mtm);
    name.setPlaceholderString(Some(ns_string!("User name")));
    name.setFrame(rect(0.0, 58.0, 260.0, 24.0));
    let password = NSSecureTextField::new(mtm);
    password.setPlaceholderString(Some(ns_string!("Password")));
    password.setFrame(rect(0.0, 26.0, 260.0, 24.0));
    let remember = unsafe {
        NSButton::checkboxWithTitle_target_action(ns_string!("Remember password in my keychain"), None, None, mtm)
    };
    remember.setFrame(rect(0.0, 0.0, 260.0, 18.0));
    let fields = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, 260.0, 82.0));
    fields.addSubview(&remember);
    fields.addSubview(&name);
    fields.addSubview(&password);
    unsafe {
        name.setNextKeyView(Some(&password));
        password.setNextKeyView(Some(&name));
    }
    alert.setAccessoryView(Some(&fields));
    alert.layout();
    let first: &NSView = if username.is_empty() { &name } else { &password };
    alert.window().setInitialFirstResponder(Some(first));

    show(&alert, window, move |answer| {
        let ok = answer == NSAlertFirstButtonReturn;
        done(ok.then(|| SignIn {
            username: name.stringValue().to_string().trim().to_string(),
            password: password.stringValue().to_string(),
            remember: remember.state() == NSControlStateValueOn,
        }));
        password.setStringValue(ns_string!(""));
    })
}
