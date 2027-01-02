//! Runs a session's process as the app does, without a server.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use objc2::AnyThread;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL};
use objc2_foundation::{NSFileCoordinator, NSFileCoordinatorReadingOptions, NSString, NSURL};

fn start(args: &str) -> (Child, ChildStdin, BufReader<ChildStdout>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_plainrdp"))
        .arg("--session")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, r#"{{"t":"Start","args":[{args}]}}"#).unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    (child, stdin, stdout)
}

fn wait(child: &mut Child, limit: Duration) -> ExitStatus {
    let since = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if since.elapsed() > limit {
            child.kill().unwrap();
            panic!("it's still running after {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn says_why_it_ended() {
    // Nothing listens on port 1.
    let (mut child, _stdin, stdout) = start(
        r#""/v:127.0.0.1:1","/size:1280x800","/scale-desktop:200","+dynamic-resolution","-clipboard","/sound","/gfx","/network:auto""#,
    );
    let lines: Vec<String> = stdout.lines().map(Result::unwrap).collect();
    assert_eq!(
        lines,
        [r#"{"t":"Ended","error":"ERRCONNECT_CONNECT_FAILED","info":""}"#],
        "and nothing else"
    );
    assert!(wait(&mut child, Duration::from_secs(5)).success());
}

#[test]
fn refuses_bad_arguments() {
    let (mut child, _stdin, stdout) = start(r#""/no-such-option""#);
    let lines: Vec<String> = stdout.lines().map(Result::unwrap).collect();
    assert_eq!(lines, [r#"{"t":"BadArgs"}"#]);
    assert!(!wait(&mut child, Duration::from_secs(5)).success());
}

#[test]
fn ends_with_the_app() {
    // A computer that takes the connection and then says nothing.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let (mut child, stdin, _stdout) = start(&format!(r#""/v:127.0.0.1:{port}""#));
    let _connection = silent.accept().unwrap();
    drop(stdin);
    wait(&mut child, Duration::from_secs(8));
}

/// The pretend computer of native/test-server.c.
struct Computer {
    child: Child,
    said: BufReader<ChildStdout>,
    port: u16,
    dir: std::path::PathBuf,
}

impl Computer {
    fn start() -> Self {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let server = root.join("native/.build/test-server");
        assert!(
            server.exists(),
            "run native/test.sh first: it builds {}",
            server.display()
        );
        // Free a moment ago is good enough here.
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!("plainrdp-test-{port}"));
        std::fs::create_dir_all(&dir).unwrap();
        let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
        let made = Command::new("/usr/bin/openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "2",
                "-subj",
                "/CN=localhost",
            ])
            .arg("-keyout")
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(made.success());
        let mut child = Command::new(server)
            .arg(port.to_string())
            .args([&cert, &key])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let said = BufReader::new(child.stdout.take().unwrap());
        let mut this = Self { child, said, port, dir };
        this.expect("ready");
        this
    }

    /// Reads on until the computer says something that starts like this.
    fn expect(&mut self, start: &str) -> String {
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.said.read_line(&mut line).unwrap();
            assert!(n > 0, "the computer went away without saying {start:?}");
            if line.starts_with(start) {
                return line.trim_end().to_string();
            }
        }
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Fails rather than hangs, by ending the session's process.
fn no_longer_than(limit: Duration, pid: u32) -> std::sync::mpsc::Sender<()> {
    let (done, wait) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if wait.recv_timeout(limit) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
    });
    done
}

/// Reads on until a message of this kind.
fn message(stdout: &mut BufReader<ChildStdout>, kind: &str) -> serde_json::Value {
    let mut line = String::new();
    loop {
        line.clear();
        assert!(
            stdout.read_line(&mut line).unwrap() > 0,
            "the session ended without {kind}"
        );
        let msg: serde_json::Value = serde_json::from_str(&line).unwrap();
        if msg["t"] == kind {
            return msg;
        }
        assert_ne!(msg["t"], "Ended", "{msg}");
    }
}

/// Reads a file, or one in a folder, telling macOS first as the Finder does.
fn read_like_the_finder(url: &NSString, inside: &str) -> String {
    let url = NSURL::URLWithString(url).unwrap();
    let coordinator = NSFileCoordinator::initWithFilePresenter(NSFileCoordinator::alloc(), None);
    let text = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let (out, inside) = (text.clone(), inside.to_string());
    let read = block2::RcBlock::new(move |url: std::ptr::NonNull<NSURL>| {
        let path = std::path::PathBuf::from(unsafe { url.as_ref() }.path().unwrap().to_string());
        let path = if inside.is_empty() { path } else { path.join(&inside) };
        *out.borrow_mut() = std::fs::read_to_string(path).unwrap();
    });
    coordinator.coordinateReadingItemAtURL_options_error_byAccessor(
        &url,
        NSFileCoordinatorReadingOptions::empty(),
        None,
        &read,
    );
    text.take()
}

/// The Mac's code of the key, not the letter's.
fn press_with_ctrl(stdin: &mut ChildStdin, key: u32) {
    for (code, down) in [(59, true), (key, true), (key, false), (59, false)] {
        writeln!(stdin, r#"{{"t":"Key","code":{code},"down":{down},"repeat":false}}"#).unwrap();
    }
}

#[test]
fn shows_and_controls_a_desktop() {
    let mut computer = Computer::start();
    let (mut child, mut stdin, mut stdout) = start(&format!(
        r#""/v:127.0.0.1:{}","/size:800x600","/scale-desktop:200","+dynamic-resolution","+clipboard","/sound","/gfx","/network:auto""#,
        computer.port
    ));
    let _limit = no_longer_than(Duration::from_secs(40), child.id());

    // This computer signs in after connecting, so FreeRDP asks early. It sends
    // nothing before the certificate is accepted.
    message(&mut stdout, "Auth");
    writeln!(
        stdin,
        r#"{{"t":"AuthReply","ok":true,"username":"me","password":"secret","domain":"HOME"}}"#
    )
    .unwrap();
    let cert = message(&mut stdout, "Cert");
    assert_eq!(cert["common_name"], "localhost");
    writeln!(stdin, r#"{{"t":"CertReply","accept":2}}"#).unwrap();
    assert_eq!(
        computer.expect("connected"),
        r#"connected 800x600 scale 200 user "me" domain "HOME" password right"#
    );
    let surface = message(&mut stdout, "Surface");
    assert_eq!(
        (surface["width"].as_u64(), surface["height"].as_u64()),
        (Some(800), Some(600))
    );

    // The picture, right side up and in the right colours.
    let name = std::ffi::CString::new(surface["name"].as_str().unwrap()).unwrap();
    let stride = surface["stride"].as_u64().unwrap() as usize;
    let picture = unsafe {
        let fd = libc::shm_open(name.as_ptr(), libc::O_RDONLY, 0 as libc::c_uint);
        assert!(fd >= 0, "{}", std::io::Error::last_os_error());
        let len = stride * 600;
        let at = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, fd, 0);
        assert_ne!(at, libc::MAP_FAILED);
        at.cast::<u8>()
    };
    let pixel = |x: usize, y: usize| unsafe {
        let p = picture.add(y * stride + x * 4);
        [p.add(2).read_volatile(), p.add(1).read_volatile(), p.read_volatile()]
    };
    let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 4);
    let since = Instant::now();
    // The last corner to be drawn.
    while !near(pixel(799, 599), [255, 196, 0]) {
        assert!(since.elapsed() < Duration::from_secs(10), "{:?}", pixel(799, 599));
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(near(pixel(0, 0), [255, 196, 0]), "{:?}", pixel(0, 0));
    assert!(near(pixel(400, 60), [59, 101, 200]), "sky: {:?}", pixel(400, 60));
    assert!(near(pixel(400, 570), [40, 76, 80]), "hills: {:?}", pixel(400, 570));

    // Ctrl+A, and a click.
    for key in [
        r#""code":59,"down":true"#,
        r#""code":0,"down":true"#,
        r#""code":0,"down":false"#,
        r#""code":59,"down":false"#,
    ] {
        writeln!(stdin, r#"{{"t":"Key",{key},"repeat":false}}"#).unwrap();
    }
    for key in ["key down 1d", "key down 1e", "key up 1e", "key up 1d"] {
        computer.expect(key);
    }
    writeln!(stdin, r#"{{"t":"Mouse","flags":36864,"x":100,"y":50,"ext":false}}"#).unwrap();
    assert_eq!(computer.expect("button"), "button 9000 100 50");

    // Typed as a login is.
    writeln!(stdin, r#"{{"t":"Type","text":"b","enter":true,"also":""}}"#).unwrap();
    for key in ["key down 30", "key up 30", "key down 1c", "key up 1c"] {
        assert_eq!(computer.expect("key"), key);
    }

    // Pasting there, and copying. The computer pastes and copies by itself when it
    // sees Ctrl+V and Ctrl+C.
    press_with_ctrl(&mut stdin, 8);
    let copied = message(&mut stdout, "Copied");
    assert_eq!(copied["clip"], "Text");
    assert_eq!(copied["data"], "Hello from the computer");
    writeln!(stdin, r#"{{"t":"Offer","text":true,"picture":true,"files":false}}"#).unwrap();
    while !computer.expect("offered").contains("text") {}
    press_with_ctrl(&mut stdin, 9);
    let wanted = message(&mut stdout, "WantPaste");
    assert_eq!(wanted["clip"], "Text");
    writeln!(stdin, r#"{{"t":"Paste","id":{},"data":"héllo\nMac"}}"#, wanted["id"]).unwrap();
    assert_eq!(computer.expect("pasted"), r"pasted h\u00e9llo\u000d\u000aMac");

    // The computer's files: they're fetched when something reads them.
    press_with_ctrl(&mut stdin, 3);
    let copied = message(&mut stdout, "Copied");
    assert_eq!(copied["clip"], "Files");
    writeln!(stdin, r#"{{"t":"TakeFiles"}}"#).unwrap();
    let took = message(&mut stdout, "TookFiles");
    let board = NSPasteboard::generalPasteboard();
    assert_eq!(took["count"], board.changeCount(), "it's the last thing copied");
    let urls: Vec<_> = board
        .pasteboardItems()
        .unwrap()
        .iter()
        .map(|i| i.stringForType(unsafe { NSPasteboardTypeFileURL }).unwrap())
        .collect();
    assert_eq!(urls.len(), 2, "a file and a folder");
    assert_eq!(read_like_the_finder(&urls[0], ""), "Hello from a file");
    assert_eq!(read_like_the_finder(&urls[1], "inner.txt"), "Hello from a folder");

    // The Mac's files.
    let file = computer.dir.join("From the Mac.txt");
    std::fs::write(&file, "Hello from the Mac").unwrap();
    let url = format!("file://{}\\r\\n", file.display()).replace(' ', "%20");
    writeln!(stdin, r#"{{"t":"Offer","text":false,"picture":false,"files":true}}"#).unwrap();
    while !computer.expect("offered").contains("FileGroupDescriptorW") {}
    press_with_ctrl(&mut stdin, 9);
    let wanted = message(&mut stdout, "WantPaste");
    assert_eq!(wanted["clip"], "Files");
    writeln!(stdin, r#"{{"t":"Paste","id":{},"data":"{url}"}}"#, wanted["id"]).unwrap();
    assert_eq!(computer.expect("pasted"), "pasted file From the Mac.txt 18");
    assert_eq!(computer.expect("contents"), "contents Hello from the Mac");

    writeln!(stdin, r#"{{"t":"Disconnect"}}"#).unwrap();
    computer.expect("disconnected");
    assert!(wait(&mut child, Duration::from_secs(8)).success());
}

#[test]
fn a_desktop_on_two_displays() {
    let mut computer = Computer::start();
    let mut child = Command::new(env!("CARGO_BIN_EXE_plainrdp"))
        .arg("--session")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let _limit = no_longer_than(Duration::from_secs(40), child.id());
    let display = |x: i32, y: i32, width: u32, height: u32, scale: u32, primary: bool| {
        format!(r#"{{"x":{x},"y":{y},"width":{width},"height":{height},"scale":{scale},"primary":{primary}}}"#)
    };
    let (main, left) = (
        display(0, 0, 1000, 700, 200, true),
        display(-800, 100, 800, 600, 100, false),
    );
    writeln!(
        stdin,
        r#"{{"t":"Start","args":["/v:127.0.0.1:{}","/size:1800x700","+dynamic-resolution","/gfx","/cert:ignore"],"displays":[{main},{left}]}}"#,
        computer.port
    )
    .unwrap();
    message(&mut stdout, "Auth");
    writeln!(
        stdin,
        r#"{{"t":"AuthReply","ok":true,"username":"me","password":"secret","domain":""}}"#
    )
    .unwrap();
    assert_eq!(
        computer.expect("started on"),
        "started on 1000x700+0+0@200* 800x600-800+100@100"
    );
    let size = |surface: serde_json::Value| (surface["width"].as_u64(), surface["height"].as_u64());
    assert_eq!(size(message(&mut stdout, "Surface")), (Some(1800), Some(700)));

    // One is taken away, and a bigger one comes.
    for (displays, said, wanted) in [
        (main.clone(), "layout 1000x700+0+0@200*", (1000, 700)),
        (
            format!("{main},{}", display(1000, -200, 1200, 900, 100, false)),
            "layout 1000x700+0+0@200* 1200x900+1000-200@100",
            (2200, 900),
        ),
    ] {
        writeln!(stdin, r#"{{"t":"LayOut","displays":[{displays}]}}"#).unwrap();
        assert_eq!(computer.expect("layout"), said);
        assert_eq!(size(message(&mut stdout, "Surface")), (Some(wanted.0), Some(wanted.1)));
    }
    // On the one on the right.
    writeln!(stdin, r#"{{"t":"Mouse","flags":36864,"x":2100,"y":850,"ext":false}}"#).unwrap();
    assert_eq!(computer.expect("button"), "button 9000 2100 850");
    writeln!(stdin, r#"{{"t":"Disconnect"}}"#).unwrap();
    assert!(wait(&mut child, Duration::from_secs(8)).success());
}
