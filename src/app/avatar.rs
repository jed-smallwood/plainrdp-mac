//! A connection's face: a picture, or initials on one of eight colours, in a
//! circle.

use std::path::Path;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{AnyThread, Message};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSBezierPath, NSBitmapImageFileType,
    NSBitmapImageRep, NSColor, NSCompositingOperation, NSDeviceRGBColorSpace, NSFont, NSFontAttributeName,
    NSFontWeightSemibold, NSForegroundColorAttributeName, NSGraphicsContext, NSImage, NSStringDrawing,
};
use objc2_foundation::{NSArray, NSDictionary, NSPoint, NSRect, NSSize};

use super::{rect, ui};
use crate::profile::{self, Profile};

/// The Mac's own colours, which it makes a little different in light and dark.
pub fn color(name: &str) -> Retained<NSColor> {
    match name {
        "blue" => NSColor::systemBlueColor(),
        "purple" => NSColor::systemPurpleColor(),
        "pink" => pink(),
        "red" => NSColor::systemRedColor(),
        "orange" => NSColor::systemOrangeColor(),
        "green" => NSColor::systemGreenColor(),
        "teal" => NSColor::systemTealColor(),
        _ => NSColor::systemGrayColor(),
    }
}

/// The Mac's own is hard to tell from its red.
fn pink() -> Retained<NSColor> {
    let choose = RcBlock::new(|look: NonNull<NSAppearance>| {
        // SAFETY: AppKit gives the appearance that it's drawing in.
        let (red, green, blue) = if is_dark(unsafe { look.as_ref() }) {
            (1.0, 0.47, 0.71)
        } else {
            (0.91, 0.30, 0.55)
        };
        let color = NSColor::colorWithSRGBRed_green_blue_alpha(red, green, blue, 1.0);
        NonNull::new(Retained::autorelease_ptr(color)).expect("a colour isn't null")
    });
    // SAFETY: the block returns a colour, as it should.
    unsafe { NSColor::colorWithName_dynamicProvider(None, &choose) }
}

pub fn is_dark(look: &NSAppearance) -> bool {
    let names = unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] };
    let best = look.bestMatchFromAppearancesWithNames(&NSArray::from_slice(&names));
    best.is_some_and(|b| &*b == names[1])
}

pub fn of(p: &Profile, side: f64) -> Retained<NSImage> {
    let picture = p.avatar_path().and_then(|path| ui::open_image(&path));
    draw(p.initials(), p.color_name(), picture, side)
}

/// `picture` wins over the initials.
pub fn draw(
    initials: String,
    color_name: &'static str,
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
        color(color_name).setFill();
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

/// A colour to choose, with a ring around the chosen one.
pub fn swatch(name: &'static str, chosen: bool, side: f64) -> Retained<NSImage> {
    let paint = RcBlock::new(move |area: NSRect| {
        let inset = |by: f64| {
            let side = area.size.width - 2.0 * by;
            NSBezierPath::bezierPathWithOvalInRect(rect(area.origin.x + by, area.origin.y + by, side, side))
        };
        color(name).setFill();
        inset(4.0).fill();
        if chosen {
            NSColor::controlAccentColor().setStroke();
            let ring = inset(1.0);
            ring.setLineWidth(2.0);
            ring.stroke();
        }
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
