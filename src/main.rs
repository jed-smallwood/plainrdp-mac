//! PlainRDP for the Mac. See DESIGN.md.

// Elsewhere, only the tests of what isn't about the Mac are run.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

#[cfg(target_os = "macos")]
mod app;
mod args;
mod dib;
mod ending;
mod frame;
mod ipc;
mod keys;
mod managers;
#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "macos")]
mod picture;
mod profile;
#[cfg(target_os = "macos")]
mod session;

#[cfg(target_os = "macos")]
fn main() {
    let arg = std::env::args().nth(1);
    match arg.as_deref() {
        // The same program runs each session, in a process of its own.
        Some("--session") => session::main(),
        Some("--version") => println!("PlainRDP {} (FreeRDP {})", env!("CARGO_PKG_VERSION"), native::version()),
        // A computer to connect to. macOS may add arguments that start with a dash.
        _ => app::run(arg.filter(|a| !a.starts_with('-'))),
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("This is PlainRDP for the Mac.");
    std::process::exit(1);
}
