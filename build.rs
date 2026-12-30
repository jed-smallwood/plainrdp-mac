//! Compiles native/session.c and links it with the libraries that
//! native/build-deps.sh builds. Elsewhere than on a Mac there's nothing to
//! link: `cargo check --target aarch64-apple-darwin` still checks the Rust,
//! and `cargo test` runs the tests that don't need a Mac.

use std::path::Path;

const FRAMEWORKS: &[&str] = &[
    "AppKit",
    "ApplicationServices",
    "AudioToolbox",
    "AVFoundation",
    "Carbon",
    "CoreAudio",
    "CoreFoundation",
    "CoreMedia",
    "CoreVideo",
    "Foundation",
    "IOKit",
    "UniformTypeIdentifiers",
    "VideoToolbox",
];

fn main() {
    println!("cargo:rerun-if-changed=native/session.c");
    println!("cargo:rerun-if-changed=native/session.h");
    println!("cargo:rerun-if-changed=native/deps/lib");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") || !cfg!(target_os = "macos") {
        return;
    }
    let deps = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("native/deps");
    assert!(
        deps.join("lib/libfreerdp3.a").exists(),
        "FreeRDP isn't built. Run native/build-deps.sh first."
    );

    cc::Build::new()
        .file("native/session.c")
        .flag("-isystem")
        .flag(deps.join("include/freerdp3").to_str().unwrap())
        .flag("-isystem")
        .flag(deps.join("include/winpr3").to_str().unwrap())
        .std("gnu11")
        .flag("-Wno-deprecated-declarations")
        .compile("prsession");

    println!("cargo:rustc-link-search=native={}", deps.join("lib").display());
    for lib in ["freerdp-client3", "freerdp3", "winpr3", "ssl", "crypto"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    println!("cargo:rustc-link-lib=z");
    println!("cargo:rustc-link-lib=cups");
    for name in FRAMEWORKS {
        println!("cargo:rustc-link-lib=framework={name}");
    }
    // WinPR asks clang's own library what an Intel processor can do, and Rust
    // leaves that library out.
    let clang = std::process::Command::new("xcrun")
        .args(["clang", "--print-resource-dir"])
        .output();
    let clang = String::from_utf8(clang.expect("Apple's Command Line Tools are installed").stdout).unwrap();
    println!("cargo:rustc-link-arg={}/lib/darwin/libclang_rt.osx.a", clang.trim());
}
