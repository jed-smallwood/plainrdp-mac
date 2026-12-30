//! Turns pictures from the clipboard into PNG and back, with the Mac's own
//! decoders. Any thread.

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSBitmapFormat, NSBitmapImageFileType, NSBitmapImageRep, NSCompositingOperation, NSDeviceRGBColorSpace,
    NSGraphicsContext, NSImageRep,
};
use objc2_foundation::{NSData, NSDictionary, NSPoint, NSRect, NSSize};

use crate::dib::{self, Pixels};

/// Most pixels in a picture for the computer. Larger ones, such as photos, are
/// shrunk.
const MAX_PIXELS: f64 = 20_000_000.0;

fn canvas(width: u32, height: u32, format: NSBitmapFormat) -> Option<Retained<NSBitmapImageRep>> {
    unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            width as isize,
            height as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            format,
            width as isize * 4,
            32,
        )
    }
}

fn png(rep: &NSBitmapImageRep) -> Option<Vec<u8>> {
    let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }?;
    Some(data.to_vec())
}

/// A PNG of any kind of picture that macOS can read.
pub fn to_png(data: &NSData) -> Option<Vec<u8>> {
    png(&*NSBitmapImageRep::imageRepWithData(data)?)
}

/// Whether it starts like one.
pub fn is_png(data: &[u8]) -> bool {
    data.starts_with(b"\x89PNG\r\n\x1a\n")
}

pub fn dib_to_png(data: &[u8]) -> Option<Vec<u8>> {
    let Pixels { width, height, rgba } = dib::read(data)?;
    let canvas = canvas(width, height, NSBitmapFormat::AlphaNonpremultiplied)?;
    let to = canvas.bitmapData();
    if to.is_null() {
        return None;
    }
    // SAFETY: the canvas has this many bytes, in rows without padding.
    unsafe { std::ptr::copy_nonoverlapping(rgba.as_ptr(), to, rgba.len()) };
    png(&canvas)
}

pub fn png_to_dib(data: &[u8]) -> Option<Vec<u8>> {
    let from = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(data))?;
    let (width, height) = (from.pixelsWide() as f64, from.pixelsHigh() as f64);
    if width < 1.0 || height < 1.0 {
        return None;
    }
    let scale = (MAX_PIXELS / (width * height)).sqrt().min(1.0);
    let side = |v: f64| (v * scale).floor().max(1.0) as u32;
    let (width, height) = (side(width), side(height));
    let canvas = canvas(width, height, NSBitmapFormat::empty())?;
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&canvas)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    let area = NSRect::new(NSPoint::ZERO, NSSize::new(width as f64, height as f64));
    let rep: &NSImageRep = &from;
    let drawn = unsafe {
        rep.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
            area,
            NSRect::ZERO,
            NSCompositingOperation::Copy,
            1.0,
            false,
            None,
        )
    };
    context.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();
    let bytes = canvas.bitmapData();
    if !drawn || bytes.is_null() {
        return None;
    }
    // SAFETY: as above.
    let mut rgba = unsafe { std::slice::from_raw_parts(bytes, width as usize * height as usize * 4) }.to_vec();
    // The canvas has the alpha multiplied in.
    for p in rgba.as_chunks_mut::<4>().0 {
        let alpha = p[3] as u32;
        for c in &mut p[..3] {
            *c = (*c as u32 * 255).checked_div(alpha).unwrap_or(0).min(255) as u8;
        }
    }
    Some(dib::write(&Pixels { width, height, rgba }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        let from = Pixels {
            width: 2,
            height: 2,
            rgba: [
                [255, 0, 0, 255],
                [0, 255, 0, 255],
                [0, 0, 255, 255],
                [255, 255, 255, 255],
            ]
            .concat(),
        };
        let png = dib_to_png(&dib::write(&from)).unwrap();
        assert!(is_png(&png));
        assert_eq!(dib::read(&png_to_dib(&png).unwrap()), Some(from));
    }
}
