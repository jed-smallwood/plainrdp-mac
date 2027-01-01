//! A session's process: `plainrdp --session`, one for each session, so that a
//! crash or hang in FreeRDP ends only that one.
//!
//! It reads FreeRDP's arguments and then what the user does from stdin, draws
//! the desktop into shared memory, and says what happens on a private copy of
//! stdout. Everything else written to stdout or stderr is the session's log.

use std::ffi::{CString, c_char, c_int, c_void};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::FromRawFd;
use std::ptr::{null_mut, slice_from_raw_parts};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use objc2_app_kit::NSPasteboard;

use crate::dib;
use crate::frame;
use crate::ipc::{Cert, Clip, Display, FromSession, Pointer, ToSession};
use crate::native::{self, PrCallbacks, PrClip, PrContext, PrDisplay, from_c};
use crate::picture;

/// How long to wait before each attempt to connect again.
const PAUSES: [u64; 8] = [0, 1, 2, 3, 5, 5, 5, 5];
/// How long FreeRDP may take to end once the app has gone.
const LAST_WORDS: Duration = Duration::from_secs(5);
/// Largest side of a pointer.
const MAX_POINTER: u32 = 384;

/// How long the app may take to hand over what's pasted.
const PASTE_PATIENCE: Duration = Duration::from_secs(10);
/// The Mac's code for the Return key.
const RETURN: u32 = 0x24;

/// FreeRDP's VERIFY_CERT_FLAG_MISMATCH.
const CERT_MISMATCH: u32 = 0x80;

/// The running session, for the threads that talk to it.
static CONTEXT: AtomicPtr<PrContext> = AtomicPtr::new(null_mut());

enum Reply {
    Cert(u32),
    Auth {
        username: String,
        password: String,
        domain: String,
    },
    /// The user cancelled, or the session is to end.
    Cancel,
}

#[derive(Default)]
struct Screen {
    writer: Option<frame::Writer>,
    /// Every name used, to remove at the end in case the app didn't.
    names: Vec<String>,
}

/// What the callbacks share. Some come on FreeRDP's other threads.
struct State {
    out: Mutex<File>,
    gone: AtomicBool,
    replies: Mutex<Receiver<Reply>>,
    screen: Mutex<Screen>,
    attempts: AtomicUsize,
    /// Answers to pastes, by number, and how many there have been.
    pastes: Mutex<Receiver<(u32, Option<String>)>>,
    pasted: AtomicUsize,
}

impl State {
    fn send(&self, msg: &FromSession) {
        let mut line = serde_json::to_string(msg).unwrap();
        line.push('\n');
        if !self.gone.load(Ordering::Acquire) && self.out.lock().unwrap().write_all(line.as_bytes()).is_err() {
            self.gone.store(true, Ordering::Release);
            stop();
        }
    }
}

/// # Safety
/// `user` must be what's in PrCallbacks.user.
unsafe fn state<'a>(user: *mut c_void) -> &'a State {
    unsafe { &*user.cast::<State>() }
}

fn stop() {
    let pc = CONTEXT.load(Ordering::Acquire);
    if !pc.is_null() {
        unsafe { native::pr_stop(pc) };
    }
}

unsafe extern "C" fn on_frame(
    user: *mut c_void,
    data: *const u8,
    width: u32,
    height: u32,
    stride: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    let state = unsafe { state(user) };
    let mut screen = state.screen.lock().unwrap();
    let same = |s: &frame::Writer| (s.width, s.height, s.stride) == (width, height, stride);
    let mut area = (x, y, w, h);
    if !screen.writer.as_ref().is_some_and(same) {
        let name = frame::name(std::process::id(), screen.names.len() as u32 + 1);
        screen.writer = match frame::Writer::create(&name, width, height, stride) {
            Ok(writer) => Some(writer),
            Err(e) => {
                eprintln!("plainrdp: no memory for a {width}x{height} desktop: {e}");
                return;
            }
        };
        screen.names.push(name.clone());
        eprintln!("plainrdp: the desktop is {width}x{height}");
        area = (0, 0, width as i32, height as i32);
        state.send(&FromSession::Surface {
            name,
            width,
            height,
            stride,
        });
    }
    if screen.writer.as_mut().is_some_and(|s| unsafe { s.copy(data, area) }) {
        state.send(&FromSession::Dirty);
    }
}

unsafe extern "C" fn on_pointer(user: *mut c_void, pixels: *const u8, width: u32, height: u32, x: u32, y: u32) {
    let pointer = if pixels.is_null() {
        Pointer::Arrow
    } else if width == 0 || height == 0 {
        Pointer::Hidden
    } else if width > MAX_POINTER || height > MAX_POINTER {
        Pointer::Arrow
    } else {
        let pixels = unsafe { &*slice_from_raw_parts(pixels, width as usize * height as usize * 4) };
        Pointer::Image {
            width,
            height,
            x,
            y,
            data: BASE64.encode(pixels),
        }
    };
    unsafe { state(user) }.send(&FromSession::Pointer(pointer));
}

unsafe extern "C" fn on_verify_cert(
    user: *mut c_void,
    host: *const c_char,
    port: u16,
    common_name: *const c_char,
    issuer: *const c_char,
    fingerprint: *const c_char,
    changed: c_int,
    old_fingerprint: *const c_char,
    flags: u32,
) -> u32 {
    let state = unsafe { state(user) };
    let cert = unsafe {
        Cert {
            host: from_c(host),
            port,
            common_name: from_c(common_name),
            issuer: from_c(issuer),
            fingerprint: from_c(fingerprint),
            changed: changed != 0,
            old_fingerprint: from_c(old_fingerprint),
            mismatch: flags & CERT_MISMATCH != 0,
        }
    };
    state.send(&FromSession::Cert(cert));
    loop {
        match state.replies.lock().unwrap().recv() {
            Ok(Reply::Cert(accept)) => return accept,
            Ok(Reply::Auth { .. }) => {}
            Ok(Reply::Cancel) | Err(_) => return 0,
        }
    }
}

/// # Safety
/// `buf` must point to `len` writable bytes.
unsafe fn copy_out(s: &str, buf: *mut c_char, len: usize) -> bool {
    let fits = s.len() < len;
    if fits {
        unsafe {
            std::ptr::copy_nonoverlapping(s.as_ptr().cast(), buf, s.len());
            *buf.add(s.len()) = 0;
        }
    }
    fits
}

unsafe extern "C" fn on_authenticate(
    user: *mut c_void,
    username: *const c_char,
    domain: *const c_char,
    user_out: *mut c_char,
    user_len: usize,
    pass_out: *mut c_char,
    pass_len: usize,
    domain_out: *mut c_char,
    domain_len: usize,
) -> c_int {
    let state = unsafe { state(user) };
    state.send(&unsafe {
        FromSession::Auth {
            username: from_c(username),
            domain: from_c(domain),
        }
    });
    loop {
        match state.replies.lock().unwrap().recv() {
            Ok(Reply::Auth {
                username,
                password,
                domain,
            }) => {
                let fits = unsafe {
                    copy_out(&username, user_out, user_len)
                        && copy_out(&password, pass_out, pass_len)
                        && copy_out(&domain, domain_out, domain_len)
                };
                if !fits {
                    eprintln!("plainrdp: the user name or password is too long");
                }
                return fits as c_int;
            }
            Ok(Reply::Cert(_)) => {}
            Ok(Reply::Cancel) | Err(_) => return 0,
        }
    }
}

unsafe extern "C" fn on_connected(user: *mut c_void) {
    unsafe { state(user) }.send(&FromSession::Connected);
}

unsafe extern "C" fn on_retry(user: *mut c_void, first: c_int) -> c_int {
    let state = unsafe { state(user) };
    if first != 0 {
        state.attempts.store(0, Ordering::Relaxed);
        state.send(&FromSession::Reconnecting);
    }
    let Some(&pause) = PAUSES.get(state.attempts.fetch_add(1, Ordering::Relaxed)) else {
        return 0;
    };
    let until = Instant::now() + Duration::from_secs(pause);
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match state.replies.lock().unwrap().recv_timeout(left) {
            Ok(Reply::Cancel) | Err(RecvTimeoutError::Disconnected) => return 0,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => return 1,
        }
    }
}

unsafe extern "C" fn on_copied(user: *mut c_void, kind: PrClip, data: *const c_void, size: usize) {
    if data.is_null() || size == 0 {
        return;
    }
    let data = unsafe { &*slice_from_raw_parts(data.cast::<u8>(), size) };
    let copied = match kind {
        native::PR_CLIP_TEXT => {
            let units = data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c));
            let text: String = char::decode_utf16(units)
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect();
            Some((Clip::Text, dib::to_mac_lines(&text)))
        }
        native::PR_CLIP_PNG => picture::is_png(data).then(|| (Clip::Png, BASE64.encode(data))),
        native::PR_CLIP_DIB => picture::dib_to_png(data).map(|png| (Clip::Png, BASE64.encode(png))),
        // The list stays here until the app wants it.
        native::PR_CLIP_FILES => Some((Clip::Files, String::new())),
        _ => None,
    };
    match copied {
        Some((clip, data)) => unsafe { state(user) }.send(&FromSession::Copied { clip, data }),
        None => eprintln!("plainrdp: couldn't read the picture that was copied"),
    }
}

unsafe extern "C" fn on_took_files(user: *mut c_void, ok: c_int) {
    let count = (ok != 0).then(|| NSPasteboard::generalPasteboard().changeCount());
    unsafe { state(user) }.send(&FromSession::TookFiles { count });
}

/// Asks the app, and waits for a while. This is the clipboard's own thread.
unsafe extern "C" fn on_paste(user: *mut c_void, kind: PrClip, size: *mut usize) -> *mut c_void {
    let state = unsafe { state(user) };
    let clip = match kind {
        native::PR_CLIP_TEXT => Clip::Text,
        native::PR_CLIP_FILES => Clip::Files,
        _ => Clip::Png,
    };
    let pastes = state.pastes.lock().unwrap();
    let id = state.pasted.fetch_add(1, Ordering::Relaxed) as u32;
    state.send(&FromSession::WantPaste { id, clip });
    let until = Instant::now() + PASTE_PATIENCE;
    let data = loop {
        match pastes.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok((answer, data)) if answer == id => break data,
            // Too late for an earlier one.
            Ok(_) => {}
            Err(_) => break None,
        }
    };
    let bytes = data.and_then(|data| match kind {
        native::PR_CLIP_TEXT => {
            let text = dib::to_windows_lines(&data);
            Some(text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>())
        }
        native::PR_CLIP_FILES => Some(data.into_bytes()),
        native::PR_CLIP_DIB => picture::png_to_dib(&BASE64.decode(data).ok()?),
        _ => BASE64.decode(data).ok(),
    });
    let Some(bytes) = bytes.filter(|b| !b.is_empty()) else {
        return null_mut();
    };
    // FreeRDP's side frees it.
    unsafe {
        let copy = libc::malloc(bytes.len());
        if !copy.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), copy.cast(), bytes.len());
            *size = bytes.len();
        }
        copy
    }
}

fn for_native(displays: &[Display]) -> Vec<PrDisplay> {
    displays.iter().map(PrDisplay::from).collect()
}

/// Passes on what the app says until it closes the pipe, which also happens
/// if it crashes. Then the session ends, whatever FreeRDP is doing.
fn read_messages(
    state: &State,
    mut stdin: impl BufRead,
    replies: Sender<Reply>,
    pastes: Sender<(u32, Option<String>)>,
) {
    let pc = CONTEXT.load(Ordering::Acquire);
    let mut line = String::new();
    loop {
        line.clear();
        if !matches!(stdin.read_line(&mut line), Ok(1..)) {
            break;
        }
        let msg = match serde_json::from_str(&line) {
            Ok(msg) => msg,
            Err(e) => {
                // Without the message, which may hold a password.
                eprintln!("plainrdp: bad message from the app, at column {}", e.column());
                continue;
            }
        };
        match msg {
            ToSession::Key { code, down, repeat } => unsafe {
                native::pr_key(pc, down as c_int, repeat as c_int, code as u32)
            },
            ToSession::Locks { flags } => unsafe { native::pr_locks(pc, flags) },
            ToSession::Mouse {
                flags,
                x,
                y,
                ext: false,
            } => unsafe { native::pr_mouse(pc, flags, x, y) },
            ToSession::Mouse { flags, x, y, ext: true } => unsafe { native::pr_mouse_ext(pc, flags, x, y) },
            ToSession::LayOut { displays } => {
                let displays = for_native(&displays);
                unsafe { native::pr_lay_out(pc, displays.as_ptr(), displays.len()) };
            }
            ToSession::CertReply { accept } => {
                let _ = replies.send(Reply::Cert(accept));
            }
            ToSession::AuthReply {
                ok: true,
                username,
                password,
                domain,
            } => {
                let _ = replies.send(Reply::Auth {
                    username,
                    password,
                    domain,
                });
            }
            ToSession::AuthReply { ok: false, .. } => {
                let _ = replies.send(Reply::Cancel);
            }
            ToSession::Offer { text, picture, files } => unsafe {
                native::pr_offer_clip(pc, text as c_int, picture as c_int, files as c_int)
            },
            ToSession::TakeFiles => unsafe { native::pr_take_files(pc) },
            ToSession::Paste { id, data } => {
                let _ = pastes.send((id, data));
            }
            ToSession::Type { text, enter, also } => {
                let utf16 = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
                let (text, also) = (utf16(&text), utf16(&also));
                let can = |t: &[u16]| t.is_empty() || unsafe { native::pr_can_type(pc, t.as_ptr(), t.len()) } != 0;
                if !can(&text) || !can(&also) {
                    eprintln!("plainrdp: some of it can't be typed, so nothing was");
                    state.send(&FromSession::CantType);
                    continue;
                }
                unsafe { native::pr_text(pc, text.as_ptr(), text.len()) };
                if enter {
                    for down in [1, 0] {
                        unsafe { native::pr_key(pc, down, 0, RETURN) };
                    }
                }
            }
            ToSession::Disconnect => break,
            ToSession::Start { .. } => {}
        }
    }
    let _ = replies.send(Reply::Cancel);
    stop();
    std::thread::sleep(LAST_WORDS);
    eprintln!("plainrdp: FreeRDP didn't end in time");
    std::process::exit(1);
}

/// Ends the session properly when told to by a signal, such as at logout.
/// Call before starting other threads: they inherit the blocked signals.
fn stop_on_signals() {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, signal);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, null_mut());
        std::thread::spawn(move || {
            let mut signal = 0;
            if libc::sigwait(&set, &mut signal) == 0 {
                eprintln!("plainrdp: ending the session (signal {signal})");
                if CONTEXT.load(Ordering::Acquire).is_null() {
                    std::process::exit(0);
                }
                stop();
            }
        });
    }
}

pub fn main() -> ! {
    // What FreeRDP prints goes to the log, not into the messages.
    let out = unsafe {
        let fd = libc::dup(1);
        libc::dup2(2, 1);
        File::from_raw_fd(fd)
    };
    let mut stdin = BufReader::new(std::io::stdin());
    let mut first = String::new();
    let start = stdin
        .read_line(&mut first)
        .ok()
        .and_then(|_| serde_json::from_str(&first).ok());
    let Some(ToSession::Start { args, displays }) = start else {
        eprintln!("plainrdp: this is for PlainRDP itself to run");
        std::process::exit(2);
    };
    stop_on_signals();

    let (sender, replies) = mpsc::channel();
    let (paster, pastes) = mpsc::channel();
    // Lives until the process ends: FreeRDP's threads may still use it.
    let state: &'static State = Box::leak(Box::new(State {
        out: Mutex::new(out),
        gone: AtomicBool::new(false),
        replies: Mutex::new(replies),
        screen: Mutex::default(),
        attempts: AtomicUsize::new(0),
        pastes: Mutex::new(pastes),
        pasted: AtomicUsize::new(0),
    }));
    let callbacks = PrCallbacks {
        user: (&raw const *state).cast_mut().cast(),
        frame: Some(on_frame),
        verify_cert: Some(on_verify_cert),
        authenticate: Some(on_authenticate),
        connected: Some(on_connected),
        retry: Some(on_retry),
        pointer: Some(on_pointer),
        copied: Some(on_copied),
        paste: Some(on_paste),
        took_files: Some(on_took_files),
    };

    // FreeRDP may write to its arguments.
    let args = std::iter::once("plainrdp").chain(args.iter().map(String::as_str));
    let mut argv: Vec<*mut c_char> = args.map(|a| native::cstring(a).into_raw()).collect();
    let pc = unsafe { native::pr_new(argv.len() as c_int, argv.as_mut_ptr(), 1, &callbacks) };
    for arg in argv {
        drop(unsafe { CString::from_raw(arg) });
    }
    if pc.is_null() {
        state.send(&FromSession::BadArgs);
        std::process::exit(2);
    }
    if displays.len() > 1 {
        let displays = for_native(&displays);
        if unsafe { native::pr_start_on(pc, displays.as_ptr(), displays.len()) } == 0 {
            eprintln!("plainrdp: FreeRDP refused these displays");
        }
    }
    CONTEXT.store(pc, Ordering::Release);
    std::thread::spawn(move || read_messages(state, stdin, sender, paster));

    // The main thread is for what macOS does there, which copying files needs.
    std::thread::spawn(move || run(state));
    dispatch2::dispatch_main()
}

/// Until the session ends, and with it the process.
fn run(state: &State) -> ! {
    let pc = CONTEXT.load(Ordering::Acquire);
    let code = unsafe { native::pr_run(pc) };
    let info = unsafe { native::pr_error_info(pc) };
    let name = |code: u32, name: unsafe extern "C" fn(u32) -> *const c_char| match code {
        0 => String::new(),
        _ => match unsafe { from_c(name(code)) } {
            name if name.is_empty() => format!("error 0x{code:08X}"),
            name => name,
        },
    };
    let (error, info) = (
        name(code, native::pr_error_name),
        name(info, native::pr_error_info_name),
    );
    eprintln!("plainrdp: the session ended: error={error:?} info={info:?}");
    state.send(&FromSession::Ended { error, info });
    for name in &state.screen.lock().unwrap().names {
        frame::unlink(name);
    }
    // pc isn't freed: another thread may be using it.
    std::process::exit(0);
}
