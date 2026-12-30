//! Pictures and text as Windows has them on its clipboard. They come from the
//! computer, so every size is checked before anything is read.

/// Bytes in the header that's written, and the shortest that's read.
const HEADER: usize = 40;
const MAX_SIDE: u32 = 16384;
const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;

/// A picture from the top left, as RGBA that isn't premultiplied.
#[derive(Debug, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Rows are padded to four bytes.
fn stride(width: usize, step: usize) -> usize {
    (width * step).div_ceil(4) * 4
}

/// Reads a 24- or 32-bit bitmap without its file header, in the usual BGR order.
/// None for others, and broken ones.
pub fn read(dib: &[u8]) -> Option<Pixels> {
    let long = |at: usize| Some(u32::from_le_bytes(dib.get(at..at + 4)?.try_into().ok()?));
    let header = long(0)? as usize;
    let (width, tall) = (long(4)?, long(8)? as i32);
    let bits = u16::from_le_bytes(dib.get(14..16)?.try_into().ok()?);
    let (compression, colors) = (long(16)?, long(32)?);
    let height = tall.unsigned_abs();
    if !(HEADER..=dib.len()).contains(&header) || colors > 256 {
        return None;
    }
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) || !matches!(bits, 24 | 32) {
        return None;
    }
    let masks = match compression {
        BI_RGB => 0,
        // After a short header; longer ones have them inside.
        BI_BITFIELDS if header == HEADER => 12,
        BI_BITFIELDS => 0,
        _ => return None,
    };
    let (w, h, step) = (width as usize, height as usize, bits as usize / 8);
    let stride = stride(w, step);
    let start = header + masks + colors as usize * 4;
    let pixels = dib.get(start..start.checked_add(stride * h)?)?;
    // 32-bit ones usually leave the fourth byte zero. It's only the alpha if some
    // pixel has one.
    let has_alpha = step == 4 && pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let row = if tall > 0 { h - 1 - y } else { y };
        let row = &pixels[row * stride..][..w * step];
        for p in row.chunks_exact(step) {
            rgba.extend([p[2], p[1], p[0], if has_alpha { p[3] } else { 255 }]);
        }
    }
    Some(Pixels { width, height, rgba })
}

/// Makes a 24-bit one. What's transparent goes on white, as Windows shows it.
pub fn write(picture: &Pixels) -> Vec<u8> {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let stride = stride(w, 3);
    let mut out = Vec::with_capacity(HEADER + stride * h);
    for v in [HEADER as u32, picture.width, picture.height] {
        out.extend(v.to_le_bytes());
    }
    // One plane, 24 bits.
    out.extend([1, 0, 24, 0]);
    out.extend(BI_RGB.to_le_bytes());
    out.extend(((stride * h) as u32).to_le_bytes());
    out.resize(HEADER, 0);
    for row in picture.rgba.chunks_exact(w * 4).rev() {
        let start = out.len();
        for p in row.as_chunks::<4>().0 {
            let on_white = |c: u8| ((c as u32 * p[3] as u32 + 255 * (255 - p[3] as u32)) / 255) as u8;
            out.extend([on_white(p[2]), on_white(p[1]), on_white(p[0])]);
        }
        out.resize(start + stride, 0);
    }
    out
}

/// Windows ends lines with CR LF, the Mac with LF.
pub fn to_windows_lines(text: &str) -> String {
    to_mac_lines(text).replace('\n', "\r\n")
}

pub fn to_mac_lines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const WHITE: [u8; 4] = [255; 4];

    fn header(width: i32, height: i32, bits: u16, compression: u32, size: usize) -> Vec<u8> {
        let mut h = Vec::new();
        h.extend((size as u32).to_le_bytes());
        h.extend(width.to_le_bytes());
        h.extend(height.to_le_bytes());
        h.extend(1u16.to_le_bytes());
        h.extend(bits.to_le_bytes());
        h.extend(compression.to_le_bytes());
        h.resize(size, 0);
        h
    }

    fn picture(width: u32, height: u32, pixels: &[[u8; 4]]) -> Pixels {
        Pixels {
            width,
            height,
            rgba: pixels.concat(),
        }
    }

    #[test]
    fn line_endings() {
        assert_eq!(to_windows_lines("a\nb\n\nc"), "a\r\nb\r\n\r\nc");
        assert_eq!(to_windows_lines("a\r\nb"), "a\r\nb");
        assert_eq!(to_mac_lines("a\r\nb\r\n"), "a\nb\n");
        assert_eq!(to_mac_lines("50%\r100%"), "50%\r100%");
    }

    #[test]
    fn reads_windows_bitmaps() {
        let expected = Some(picture(2, 2, &[RED, GREEN, BLUE, WHITE]));
        // Bottom row first, and a fourth byte of zero.
        let pixels = [255, 0, 0, 0, 255, 255, 255, 0, 0, 0, 255, 0, 0, 255, 0, 0];
        assert_eq!(read(&[header(2, 2, 32, 0, 40), pixels.to_vec()].concat()), expected);
        // Masks after a short header, or inside a long one.
        assert_eq!(
            read(&[header(2, 2, 32, 3, 40), vec![0; 12], pixels.to_vec()].concat()),
            expected
        );
        assert_eq!(read(&[header(2, 2, 32, 3, 124), pixels.to_vec()].concat()), expected);
        // Top row first, with rows padded to eight bytes.
        let padded = vec![0, 0, 255, 0, 255, 0, 0, 0, 255, 0, 0, 255, 255, 255, 0, 0];
        assert_eq!(read(&[header(2, -2, 24, 0, 40), padded].concat()), expected);
    }

    #[test]
    fn reads_transparency() {
        let dib = [header(2, 1, 32, 0, 40), vec![0, 0, 255, 128, 0, 0, 0, 0]].concat();
        assert_eq!(read(&dib), Some(picture(2, 1, &[[255, 0, 0, 128], [0; 4]])));
    }

    #[test]
    fn writes_windows_bitmaps() {
        let from = picture(3, 2, &[RED, GREEN, BLUE, WHITE, [0; 4], [0, 0, 0, 128]]);
        let gray = [127, 127, 127, 255];
        assert_eq!(
            read(&write(&from)),
            Some(picture(3, 2, &[RED, GREEN, BLUE, WHITE, WHITE, gray]))
        );
    }

    #[test]
    fn refuses_broken_bitmaps() {
        let with = |mut h: Vec<u8>, changes: &[(usize, u8)], more: usize| {
            for &(at, v) in changes {
                h[at] = v;
            }
            h.resize(h.len() + more, 0);
            h
        };
        assert_eq!(read(&[1, 2, 3]), None);
        assert_eq!(read(&header(100, 100, 32, 0, 40)), None);
        assert_eq!(read(&with(header(70000, 1, 32, 0, 40), &[], 280_000)), None);
        assert_eq!(read(&with(header(16384, i32::MIN, 32, 0, 40), &[], 100)), None);
        assert_eq!(read(&with(header(2, 2, 8, 0, 40), &[], 100)), None);
        assert_eq!(read(&with(header(2, 2, 32, 0, 40), &[(0, 255), (3, 127)], 100)), None);
        assert_eq!(read(&with(header(2, 2, 32, 0, 40), &[(35, 127)], 100)), None);
    }
}
