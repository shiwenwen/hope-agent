//! Never score candidates or crop the desktop. A foreground window can
//! completely cover the target, so only the target window's image is valid.
use super::super::{
    ax_window_number, element_bounds, encode_rgba_as_jpeg, xcap_window_bounds, MacControlBounds,
    Window,
};
use super::super::{CFDataGetBytePtr, CFDataGetLength, CFDataRef, CFStringRef};
use super::*;

extern "C" {
    fn HACopyWindowPixels(
        pid: i32,
        title: CFStringRef,
        number: u32,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        out_width: *mut u32,
        out_height: *mut u32,
        out_id: *mut u32,
    ) -> CFDataRef;
}

fn screen_capture_kit(window: &Node, title: &str) -> Option<(image::RgbaImage, u32)> {
    let raw = window.0.as_ptr();
    let pid = ax_pid(raw)?;
    let title = cf_string(title).ok()?;
    let number = ax_window_number(raw).unwrap_or(0);
    let b = element_bounds(raw)?;
    let (mut width, mut height, mut id) = (0, 0, 0);
    // SAFETY: the synchronous shim borrows the title and output slots only
    // during this call, returning +1 CFData independent of any late callback.
    let data = CfOwned::new(unsafe {
        HACopyWindowPixels(
            pid,
            title.as_ptr(),
            number,
            b.x,
            b.y,
            b.width,
            b.height,
            &mut width,
            &mut height,
            &mut id,
        )
    })?;
    if !(1..=1280).contains(&width) || !(1..=960).contains(&height) {
        return None;
    }
    let len = (width * height * 4) as usize;
    // SAFETY: the non-null CFData stays retained for the length check and
    // copy, with an exact size bounded above.
    let bytes = unsafe {
        let ptr = CFDataGetBytePtr(data.as_ptr());
        if ptr.is_null() || CFDataGetLength(data.as_ptr()) != len as isize {
            return None;
        }
        std::slice::from_raw_parts(ptr, len).to_vec()
    };
    Some((image::RgbaImage::from_raw(width, height, bytes)?, id))
}

fn matches_bounds(expected: &MacControlBounds, actual: &MacControlBounds) -> bool {
    expected.width > 0.0
        && expected.height > 0.0
        && (expected.x - actual.x).abs() <= 1.0
        && (expected.y - actual.y).abs() <= 1.0
        && (expected.width - actual.width).abs() <= 1.0
        && (expected.height - actual.height).abs() <= 1.0
}

fn target_window(window: &Node, title: &str) -> Option<Window> {
    let raw = window.0.as_ptr();
    let pid = u32::try_from(ax_pid(raw)?).ok()?;
    let number = ax_window_number(raw);
    let mut candidates = Window::all()
        .ok()?
        .into_iter()
        .filter(|w| w.pid().ok() == Some(pid) && w.title().ok().as_deref() == Some(title));
    let selected = candidates.next()?;
    if candidates.next().is_some() || selected.is_minimized().ok()? {
        return None;
    }
    match number {
        Some(id) if selected.id().ok()? != id => None,
        // AppKit frequently omits AXWindowNumber. Require simultaneously
        // unique PID + exact title + matching AX/CG point bounds in that case.
        None if !matches_bounds(&element_bounds(raw)?, &xcap_window_bounds(&selected)?) => None,
        _ => Some(selected),
    }
}

fn legacy_capture(window: &Node, title: &str) -> Option<image::RgbaImage> {
    let selected = target_window(window, title)?;
    let id = selected.id().ok()?;
    if id == 0 || Ax.foreground_excluding(window).is_err() {
        return None;
    }
    let pixels = selected.capture_image().ok()?;
    if pixels.width() == 0 || pixels.height() == 0 || target_window(window, title)?.id().ok()? != id
    {
        return None;
    }
    Some(pixels)
}

pub(super) fn capture(window: &Node, title: &str) -> Option<WindowImage> {
    if ha_core::permissions::raw_system_permission_probe("screen_recording") != Some(true) {
        return None;
    }
    let pixels = if objc2::available!(macos = 14.0) {
        screen_capture_kit(window, title)?.0
    } else {
        legacy_capture(window, title)?
    };
    encode_preview(pixels)
}

pub(super) fn identified(window: &Node, title: &str) -> Option<(WindowImage, u32)> {
    if !objc2::available!(macos = 14.0)
        || ha_core::permissions::raw_system_permission_probe("screen_recording") != Some(true)
    {
        return None;
    }
    let (pixels, id) = screen_capture_kit(window, title)?;
    if id == 0 {
        return None;
    }
    Some((encode_preview(pixels)?, id))
}

fn encode_preview(pixels: image::RgbaImage) -> Option<WindowImage> {
    // A fully occluded or off-space window can yield a correctly sized but
    // completely transparent buffer. Do not present a blank JPEG as live.
    if !pixels.pixels().any(|p| p[3] != 0) {
        return None;
    }
    let pixels = if pixels.width() > 1280 || pixels.height() > 960 {
        image::DynamicImage::ImageRgba8(pixels)
            .thumbnail(1280, 960)
            .to_rgba8()
    } else {
        pixels
    };
    let (jpeg, width, height) = encode_rgba_as_jpeg(pixels, "background window").ok()?;
    Some(WindowImage {
        jpeg,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_transparent_frames_and_preserve_aspect_ratio() {
        assert!(encode_preview(image::RgbaImage::new(500, 392)).is_none());
        let frame = encode_preview(image::RgbaImage::from_pixel(
            1600,
            400,
            image::Rgba([8, 9, 10, 255]),
        ))
        .unwrap();
        assert_eq!((frame.width, frame.height), (1280, 320));
    }

    #[test]
    fn require_exact_point_geometry_when_ax_omits_the_window_number() {
        let b = MacControlBounds {
            x: -123.0,
            y: 54.0,
            width: 330.0,
            height: 480.0,
        };
        assert!(matches_bounds(&b, &MacControlBounds { width: 329.5, ..b }));
        assert!(!matches_bounds(&b, &MacControlBounds { x: 123.0, ..b }));
        assert!(!matches_bounds(
            &b,
            &MacControlBounds { height: 483.0, ..b }
        ));
    }
}
