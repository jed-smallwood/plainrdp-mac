//! A connection's face: a picture, or initials on one of eight colours, in a
//! circle.

use std::path::Path;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{AnyThread, Message};
use objc2_app_kit::{
    NSBezierPath, NSBitmapImageFileType, NSBitmapImageRep, NSColor, NSCompositingOperation, NSDeviceRGBColorSpace,
    NSFont, NSFontAttributeName, NSFontWeightSemibold, NSForegroundColorAttributeName, NSGraphicsContext, NSImage,
    NSStringDrawing,
};
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize};

use super::{rect, ui};
use crate::profile::{self, Profile};

pub fn color(rgb: (f64, f64, f64)) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(rgb.0, rgb.1, rgb.2, 1.0)
}

pub fn of(p: &Profile, side: f64) -> Retained<NSImage> {
    let picture = p.avatar_path().and_then(|path| ui::open_image(&path));
    draw(p.initials(), p.palette_entry().1, picture, side)
}

/// `picture` wins over the initials.
pub fn draw(
    initials: String,
    rgb: (f64, f64, f64),
    picture: Option<Retained<NSImage>>,
    side: f64,
) -> Retained<NSImage> {
    let paint = RcBlock::new(move |area: NSRect| {
        let circle = NSBezierPath::bezierPathWithOvalInRect(area);
        if let Some(picture) = &picture {
            circle.addClip();
            draw_cropped(picture, area);
            return Bool::YES;
        }
        color(rgb).setFill();
        circle.fill();
        let share = if initials.chars().count() > 2 { 0.34 } else { 0.42 };
        let font = unsafe { NSFont::systemFontOfSize_weight(area.size.height * share, NSFontWeightSemibold) };
        let white = NSColor::whiteColor();
        let looks: Retained<NSDictionary<_, AnyObject>> = unsafe {
            NSDictionary::from_slices(
                &[NSFontAttributeName, NSForegroundColorAttributeName],
                &[&***font as &AnyObject, &***white],
            )
        };
        let initials = ui::text(&initials);
        unsafe {
            let size = initials.sizeWithAttributes(Some(&looks));
            let at = NSPoint::new(
                area.origin.x + (area.size.width - size.width) / 2.0,
                area.origin.y + (area.size.height - size.height) / 2.0,
            );
            initials.drawAtPoint_withAttributes(at, Some(&looks));
        }
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(side, side), false, &paint)
}

/// A dot for how a connection is doing.
pub fn dot(color: &NSColor, side: f64) -> Retained<NSImage> {
    let color = color.retain();
    let paint = RcBlock::new(move |area: NSRect| {
        color.setFill();
        NSBezierPath::bezierPathWithOvalInRect(area).fill();
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(side, side), false, &paint)
}

/// The middle of a picture, as large as fits.
fn draw_cropped(picture: &NSImage, area: NSRect) {
    let size = picture.size();
    let side = size.width.min(size.height);
    let middle = rect((size.width - side) / 2.0, (size.height - side) / 2.0, side, side);
    picture.drawInRect_fromRect_operation_fraction(area, middle, NSCompositingOperation::SourceOver, 1.0);
}

/// Copies a picture into the avatars folder as a 256-pixel square PNG, cropped to
/// the middle. Returns its file name.
pub fn store(source: &Path) -> Result<String, String> {
    const SIDE: isize = 256;
    let failed = || format!("{} isn’t a picture that PlainRDP can use.", source.display());
    let picture = ui::open_image(source).ok_or_else(failed)?;
    let copy = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), std::ptr::null_mut(), SIDE, SIDE, 8, 4, true, false, NSDeviceRGBColorSpace, 0, 0,
        )
    }
    .ok_or_else(failed)?;
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&copy).ok_or_else(failed)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    draw_cropped(&picture, rect(0.0, 0.0, SIDE as f64, SIDE as f64));
    context.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();
    let png = unsafe { copy.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }
        .ok_or_else(failed)?;

    let dir = profile::avatars_dir();
    let file = format!("{}.png", profile::new_id());
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join(&file), png.to_vec()))
        .map_err(|e| format!("The picture couldn’t be saved: {e}."))?;
    Ok(file)
}
