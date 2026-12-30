//! Signing in to Proton Pass without a terminal: runs `pass-cli login`, opens the
//! page it names, and waits while the user signs in there.

use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2::MainThreadOnly;
use objc2_app_kit::{NSAlert, NSWindow, NSWorkspace};
use objc2_foundation::{NSURL, ns_string};

use super::{MainOnly, on_main, ui};
use crate::managers;

/// Asks on a window. `done` says whether it worked; errors are shown here.
pub fn sign_in(window: &NSWindow, done: impl Fn(bool) + 'static) {
    let mtm = window.mtm();
    let failed = |message: &str| ui::tell(mtm, Some(window), "Couldn’t Sign In to Proton Pass", message);
    let tool = match managers::pass_cli() {
        Ok(tool) => tool,
        Err(e) => return failed(&e),
    };
    // Both streams into one pipe.
    let (reader, writer) = match std::io::pipe() {
        Ok(pipe) => pipe,
        Err(e) => return failed(&e.to_string()),
    };
    let child = writer.try_clone().and_then(|errors| {
        Command::new(tool)
            .arg("login")
            // It would open the page itself with `open`; once is enough.
            .env("PATH", "/nonexistent")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(errors)
            .spawn()
    });
    let child = match child {
        Ok(child) => Arc::new(Mutex::new(child)),
        Err(e) => return failed(&format!("The Proton Pass tool couldn’t be started: {e}.")),
    };

    let alert = NSAlert::new(mtm);
    alert.setMessageText(ns_string!("Sign In to Proton Pass"));
    alert.setInformativeText(ns_string!(
        "Sign in to your Proton account in your browser. PlainRDP carries on when you’re done."
    ));
    alert.addButtonWithTitle(ns_string!("Cancel"));
    let sheet = alert.window();
    let stopped = Rc::new(RefCell::new(false));
    {
        let (stopped, child) = (stopped.clone(), child.clone());
        let cancel = RcBlock::new(move |_| {
            // Also when it's taken away at the end; then this does nothing.
            stopped.replace(true);
            let _ = child.lock().unwrap().kill();
        });
        alert.beginSheetModalForWindow_completionHandler(window, Some(&cancel));
    }

    let waiting = MainOnly::new((objc2::Message::retain(window), sheet, stopped, done));
    std::thread::spawn(move || {
        let (mut opened, mut last) = (false, String::new());
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            let line = managers::strip_ansi(&line);
            match managers::sign_in_url(&line) {
                Some(url) if !opened => {
                    opened = true;
                    on_main(move || {
                        if let Some(url) = NSURL::URLWithString(&ui::text(&url)) {
                            NSWorkspace::sharedWorkspace().openURL(&url);
                        }
                    });
                }
                _ if !line.trim().is_empty() => last = line.trim().trim_start_matches("Error:").trim().to_string(),
                _ => {}
            }
        }
        let ok = child.lock().unwrap().wait().is_ok_and(|s| s.success());
        on_main(move || {
            let (window, sheet, stopped, done) = waiting.take();
            if stopped.replace(true) {
                return;
            }
            window.endSheet(&sheet);
            if !ok {
                let message = if last.is_empty() { "It didn’t say why." } else { &last };
                ui::tell(window.mtm(), Some(&window), "Couldn’t Sign In to Proton Pass", message);
            }
            done(ok);
        });
    });
}
