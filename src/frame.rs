//! The remote desktop's picture, in memory that a session's process writes
//! and the app reads.

use std::ffi::{CString, c_void};
use std::io::{Error, Result};

/// Largest side of a desktop. FreeRDP and servers stop well short of it.
const MAX_SIDE: u32 = 16384;

/// The app takes only names a session's own process could have made. A Mac
/// allows 31 characters.
pub fn name(pid: u32, count: u32) -> String {
    format!("/prdp.{pid}.{count}")
}

fn is_name_of(pid: u32, name: &str) -> bool {
    name.strip_prefix(&format!("/prdp.{pid}."))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

pub fn unlink(name: &str) {
    if let Ok(name) = CString::new(name) {
        unsafe { libc::shm_unlink(name.as_ptr()) };
    }
}

struct Map {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: it's plain memory; whoever owns the Map may use it from any thread.
unsafe impl Send for Map {}

impl Map {
    fn new(fd: libc::c_int, len: usize, access: libc::c_int) -> Result<Self> {
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, access, libc::MAP_SHARED, fd, 0) };
        if ptr == libc::MAP_FAILED {
            Err(Error::last_os_error())
        } else {
            Ok(Self { ptr: ptr.cast(), len })
        }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr.cast::<c_void>(), self.len) };
    }
}

/// Closes the file when dropped; what's mapped stays.
struct Fd(libc::c_int);

impl Drop for Fd {
    fn drop(&mut self) {
        unsafe { libc::close(self.0) };
    }
}

fn open(name: &str, flags: libc::c_int) -> Result<Fd> {
    let name = CString::new(name)?;
    let fd = unsafe { libc::shm_open(name.as_ptr(), flags, 0o600 as libc::c_uint) };
    if fd < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(Fd(fd))
    }
}

/// The side that draws.
pub struct Writer {
    map: Map,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

impl Writer {
    pub fn create(name: &str, width: u32, height: u32, stride: u32) -> Result<Self> {
        let len = stride as usize * height as usize;
        let fd = open(name, libc::O_CREAT | libc::O_EXCL | libc::O_RDWR)?;
        let map = if unsafe { libc::ftruncate(fd.0, len as libc::off_t) } != 0 {
            Err(Error::last_os_error())
        } else {
            Map::new(fd.0, len, libc::PROT_READ | libc::PROT_WRITE)
        };
        if map.is_err() {
            unlink(name);
        }
        Ok(Self {
            map: map?,
            width,
            height,
            stride,
        })
    }

    /// Copies the area (x, y, w, h) of a picture laid out like this one.
    /// False if none of it is inside.
    ///
    /// # Safety
    /// `data` must point to `stride * height` readable bytes.
    pub unsafe fn copy(&mut self, data: *const u8, (x, y, w, h): (i32, i32, i32, i32)) -> bool {
        let clamp = |v: i64, max: u32| v.clamp(0, max as i64) as usize;
        let (x0, x1) = (clamp(x as i64, self.width), clamp(x as i64 + w as i64, self.width));
        let (y0, y1) = (clamp(y as i64, self.height), clamp(y as i64 + h as i64, self.height));
        if x1 <= x0 || y1 <= y0 {
            return false;
        }
        for row in y0..y1 {
            let at = row * self.stride as usize + x0 * 4;
            unsafe { std::ptr::copy_nonoverlapping(data.add(at), self.map.ptr.add(at), (x1 - x0) * 4) };
        }
        true
    }
}

/// The side that shows it.
pub struct Reader {
    map: Map,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

impl Reader {
    /// Opens what the process `pid` announced. That process handles data from
    /// the server, so nothing it says is trusted: the name must be one of its
    /// own, the size sane, and the memory at least as big as the picture.
    pub fn open(pid: u32, name: &str, width: u32, height: u32, stride: u32) -> std::result::Result<Self, String> {
        if !is_name_of(pid, name) {
            return Err(format!("refused a frame named {name:?}"));
        }
        let sides = 1..=MAX_SIDE;
        if !sides.contains(&width) || !sides.contains(&height) || !(width * 4..=MAX_SIDE * 8).contains(&stride) {
            return Err(format!("refused a {width}x{height} frame, stride {stride}"));
        }
        let len = stride as usize * height as usize;
        let fd = open(name, libc::O_RDONLY).map_err(|e| format!("couldn't open {name}: {e}"))?;
        // Nobody else needs the name now.
        unlink(name);
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd.0, &mut stat) } != 0 || (stat.st_size as u64) < len as u64 {
            return Err(format!("refused {name}: smaller than its frame"));
        }
        let map = Map::new(fd.0, len, libc::PROT_READ).map_err(|e| format!("couldn't map {name}: {e}"))?;
        Ok(Self {
            map,
            width,
            height,
            stride,
        })
    }

    /// Where the picture is, and how many bytes. It can change at any time, so
    /// it's copied rather than lent as a slice.
    pub fn raw(&self) -> (*const u8, usize) {
        (self.map.ptr, self.map.len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_one_side_draws_the_other_sees() {
        let pid = std::process::id();
        let name = name(pid, 1);
        let mut writer = Writer::create(&name, 4, 2, 16).unwrap();
        let reader = Reader::open(pid, &name, 4, 2, 16).unwrap();
        let picture: Vec<u8> = (1..=32).collect();
        // The right half of the second row, and beyond.
        assert!(unsafe { writer.copy(picture.as_ptr(), (2, 1, 100, 100)) });
        assert!(!unsafe { writer.copy(picture.as_ptr(), (4, 0, 1, 1)) });
        let (ptr, len) = reader.raw();
        let seen = unsafe { std::slice::from_raw_parts(ptr, len) };
        assert_eq!(&seen[..24], &[0; 24]);
        assert_eq!(&seen[24..], &picture[24..]);
        assert!(Reader::open(pid, &name, 4, 2, 16).is_err(), "the name is gone");
    }

    #[test]
    fn refuses_what_it_shouldnt_open() {
        let pid = std::process::id();
        let name = name(pid, 2);
        let _writer = Writer::create(&name, 4, 2, 16).unwrap();
        assert!(Reader::open(pid + 1, &name, 4, 2, 16).is_err());
        assert!(Reader::open(pid, "/prdp.1/../x", 4, 2, 16).is_err());
        assert!(Reader::open(pid, &name, 4, 2, 8).is_err(), "stride too small");
        assert!(Reader::open(pid, &name, 0, 2, 16).is_err());
        assert!(Reader::open(pid, &name, u32::MAX, u32::MAX, u32::MAX).is_err());
        assert!(
            Reader::open(pid, &name, 4096, 4096, 16384).is_err(),
            "bigger than the memory"
        );
    }
}
