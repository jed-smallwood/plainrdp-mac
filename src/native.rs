//! native/session.h, the C layer over libfreerdp.

use std::ffi::{CStr, CString, c_char, c_int, c_void};

#[repr(C)]
pub struct PrContext {
    _private: [u8; 0],
}

/// Clipboard kinds: UTF-16 text, a PNG, a Windows bitmap, or files.
pub type PrClip = c_int;
pub const PR_CLIP_TEXT: PrClip = 0;
pub const PR_CLIP_PNG: PrClip = 1;
pub const PR_CLIP_DIB: PrClip = 2;
pub const PR_CLIP_FILES: PrClip = 3;

/// All of them have to be set.
#[repr(C)]
pub struct PrCallbacks {
    pub user: *mut c_void,
    pub frame: Option<unsafe extern "C" fn(*mut c_void, *const u8, u32, u32, u32, i32, i32, i32, i32)>,
    pub verify_cert: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            u16,
            *const c_char,
            *const c_char,
            *const c_char,
            c_int,
            *const c_char,
            u32,
        ) -> u32,
    >,
    pub authenticate: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            *const c_char,
            *mut c_char,
            usize,
            *mut c_char,
            usize,
            *mut c_char,
            usize,
        ) -> c_int,
    >,
    pub connected: Option<unsafe extern "C" fn(*mut c_void)>,
    pub retry: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>,
    pub pointer: Option<unsafe extern "C" fn(*mut c_void, *const u8, u32, u32, u32, u32)>,
    pub copied: Option<unsafe extern "C" fn(*mut c_void, PrClip, *const c_void, usize)>,
    pub paste: Option<unsafe extern "C" fn(*mut c_void, PrClip, *mut usize) -> *mut c_void>,
    pub took_files: Option<unsafe extern "C" fn(user: *mut c_void, ok: c_int)>,
}

unsafe extern "C" {
    fn freerdp_get_version_string() -> *const c_char;
    pub fn pr_new(argc: c_int, argv: *mut *mut c_char, video: c_int, cb: *const PrCallbacks) -> *mut PrContext;
    pub fn pr_run(pc: *mut PrContext) -> u32;
    pub fn pr_error_info(pc: *mut PrContext) -> u32;
    pub fn pr_error_name(code: u32) -> *const c_char;
    pub fn pr_error_info_name(code: u32) -> *const c_char;
    // These may be called from any thread.
    pub fn pr_stop(pc: *mut PrContext);
    pub fn pr_resize(pc: *mut PrContext, width: u32, height: u32, scale: u32);
    pub fn pr_key(pc: *mut PrContext, down: c_int, repeat: c_int, key: u32);
    pub fn pr_mouse(pc: *mut PrContext, flags: u16, x: u16, y: u16);
    pub fn pr_mouse_ext(pc: *mut PrContext, flags: u16, x: u16, y: u16);
    pub fn pr_offer_clip(pc: *mut PrContext, has_text: c_int, has_picture: c_int, has_files: c_int);
    pub fn pr_take_files(pc: *mut PrContext);
    pub fn pr_text(pc: *mut PrContext, utf16: *const u16, len: usize);
    pub fn pr_can_type(pc: *mut PrContext, utf16: *const u16, len: usize) -> c_int;
    pub fn pr_locks(pc: *mut PrContext, flags: u32);
}

pub fn version() -> String {
    unsafe { from_c(freerdp_get_version_string()) }
}

pub fn cstring(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap()
}

/// # Safety
/// `p` must be null or a valid NUL-terminated string.
pub unsafe fn from_c(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}
