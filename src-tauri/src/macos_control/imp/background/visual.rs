//! One exact OCR label in one window. No caller coordinates, OCR transcript,
//! screenshots on disk or fallback from a failed AXPress to a second click.
use super::super::{
    attribute_bool, checked_action_names, element_bounds, recognize_text, AnyObject, CFStringRef,
    MacControlBounds, MacControlOcrRawTextBlock, MacControlOcrRecognitionLevel, NSDictionary,
    VNImageOption, VNImageRequestHandler,
};
use super::*;
use ha_mac::background::{VisualMethod, VisualTarget};
use objc2::AnyThread;
use std::time::{Duration, Instant};

const UNAVAILABLE: &str =
    "Cannot confirm one safe, visible visual target. Check the window and label. No click sent.";
const MIN_CONFIDENCE: f32 = 0.80;

extern "C" {
    fn HAVisualWindowClick(
        pid: i32,
        window: u32,
        title: CFStringRef,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        local_x: f64,
        local_y: f64,
    ) -> i32;
}

// In a mostly Latin window auto-detection can misclassify short Han
// labels. Use the requested script without guessing from private pixels,
// relaxing the confidence threshold or applying spelling corrections.
fn label_languages(label: &str, expected: Option<&str>) -> Vec<String> {
    let chars = label.chars().chain(expected.unwrap_or_default().chars());
    if chars.clone().any(|c| matches!(c, '\u{3040}'..='\u{30ff}')) {
        return vec!["ja-JP".into(), "en-US".into()];
    }
    if chars.clone().any(|c| matches!(c, '\u{ac00}'..='\u{d7af}')) {
        return vec!["ko-KR".into(), "en-US".into()];
    }
    if chars
        .clone()
        .any(|c| matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}'))
    {
        return vec!["zh-Hans".into(), "zh-Hant".into(), "en-US".into()];
    }
    Vec::new()
}

fn recognize(image: &WindowImage, languages: &[String]) -> Option<Vec<MacControlOcrRawTextBlock>> {
    objc2::rc::autoreleasepool(|_| {
        let data = objc2_foundation::NSData::with_bytes(&image.jpeg);
        let options = NSDictionary::<VNImageOption, AnyObject>::new();
        let handler = VNImageRequestHandler::initWithData_options(
            VNImageRequestHandler::alloc(),
            &data,
            &options,
        );
        recognize_text(
            &handler,
            MacControlOcrRecognitionLevel::Accurate,
            languages,
            image.width as f64,
            image.height as f64,
            super::super::TextRecognition::LiteralLabel,
        )
        .ok()
    })
}

// Vision may compile its on-device model on first use. No AX handles leave
// the worker and the recognizer has no authority to post an event. Abandon
// the result promptly on Stop or takeover. Bound detached work to one job.
fn observe(
    window: &Node,
    image: WindowImage,
    languages: Vec<String>,
    stopped: &dyn Fn() -> bool,
) -> Option<(WindowImage, Vec<MacControlOcrRawTextBlock>)> {
    static PROCESSING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if stopped() {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("mac-window-ocr".into())
        .spawn(move || {
            let Ok(guard) = PROCESSING.try_lock() else {
                return;
            };
            let blocks = recognize(&image, &languages);
            drop(guard);
            let _ = tx.send((image, blocks));
        })
        .ok()?;
    let start = Instant::now();
    let mut check = Instant::now();
    while !stopped() && start.elapsed() < Duration::from_secs(40) {
        if check.elapsed() >= Duration::from_millis(120) {
            Ax.foreground_excluding(window).ok()?;
            check = Instant::now();
        }
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok((image, blocks)) if !stopped() => return Some((image, blocks?)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            _ => return None,
        }
    }
    None
}

fn exact<'a>(blocks: &'a [MacControlOcrRawTextBlock], label: &str) -> Option<&'a MacControlBounds> {
    let mut matches = blocks.iter().filter(|b| b.text.trim() == label);
    let hit = matches.next()?;
    // Count ambiguous low-confidence copies too.
    (matches.next().is_none() && hit.confidence >= MIN_CONFIDENCE).then_some(&hit.image_bounds)
}

pub(super) fn has_label(
    window: &Node,
    title: &str,
    control_label: &str,
    expected: &str,
    stopped: &dyn Fn() -> bool,
) -> Option<bool> {
    if stopped() || Ax.foreground_excluding(window).is_err() {
        return None;
    }
    let (image, _) = preview::identified(window, title)?;
    if stopped() {
        return None;
    }
    // Use the same recognition languages as the pre-click absence check.
    let (_, blocks) = observe(
        window,
        image,
        label_languages(control_label, Some(expected)),
        stopped,
    )?;
    Some(exact(&blocks, expected).is_some())
}

fn geometry(b: &MacControlBounds) -> Option<[i64; 4]> {
    let values = [b.x, b.y, b.width, b.height];
    if !values.iter().all(|v| v.is_finite() && v.abs() < 1e7) || b.width <= 0.0 || b.height <= 0.0 {
        return None;
    }
    Some(values.map(|v| v.round() as i64))
}

fn point(
    hit: &MacControlBounds,
    width: u32,
    height: u32,
    frame: &MacControlBounds,
) -> Option<[i64; 2]> {
    geometry(frame)?;
    geometry(hit)?;
    if width == 0
        || height == 0
        || hit.x < 0.0
        || hit.y < 0.0
        || hit.x + hit.width > width as f64
        || hit.y + hit.height > height as f64
    {
        return None;
    }
    let x = ((hit.x + hit.width * 0.5) * frame.width / width as f64).round();
    let y = ((hit.y + hit.height * 0.5) * frame.height / height as f64).round();
    // Exclude window chrome and resize borders.
    (x >= 4.0 && x < frame.width - 4.0 && y >= 40.0 && y < frame.height - 4.0)
        .then_some([x as i64, y as i64])
}

fn resolve(
    window: &Node,
    frame: &MacControlBounds,
    label: &str,
    position: [i64; 2],
    stopped: &dyn Fn() -> bool,
) -> Option<(Node, VisualMethod)> {
    let mut hit = None;
    let x = frame.x + position[0] as f64;
    let y = frame.y + position[1] as f64;
    observation::walk(window, stopped, |node, role, private| {
        let raw = node.0.as_ptr();
        if node == window {
            return (!private && role == "AXWindow").then_some(true);
        }
        if matches!(
            role,
            "AXSheet" | "AXDrawer" | "AXWindow" | "AXPopover" | "AXDialog"
        ) {
            return None;
        }
        let Some(b) = element_bounds(raw) else {
            return (!private && !controls::candidate(role)).then_some(true);
        };
        if b.width == 0.0 || b.height == 0.0 {
            return Some(false);
        }
        geometry(&b)?;
        if x < b.x || y < b.y || x >= b.x + b.width || y >= b.y + b.height {
            return Some(false);
        }
        if private
            || !ax_elements_equal(copy_attribute(raw, "AXWindow")?.as_ptr(), window.0.as_ptr())
        {
            return None;
        }
        if let Some(enabled) = optional_attribute(raw, "AXEnabled").ok()? {
            if !cf_bool(enabled.as_ptr())? {
                return None;
            }
        }
        // An unreadable action list must never authorize a window event.
        let pressable = checked_action_names(raw)?.iter().any(|a| a == "AXPress");
        if !pressable
            && matches!(
                role,
                "AXGroup"
                    | "AXImage"
                    | "AXStaticText"
                    | "AXUnknown"
                    | "AXWebArea"
                    | "AXScrollArea"
                    | "AXLayoutArea"
            )
        {
            return Some(true);
        }
        if !pressable
            || hit.is_some()
            || attribute_bool(raw, "AXEnabled") != Some(true)
            || !(controls::candidate(role) || matches!(role, "AXGroup" | "AXImage" | "AXUnknown"))
            || role == "AXScrollBar"
        {
            return None;
        }
        if let Some(sr) = optional_attribute(raw, "AXSubrole").ok()? {
            if !matches!(
                string_value(&sr)?.as_str(),
                "AXUnknown" | "AXSwitch" | "AXTabButton"
            ) {
                return None;
            }
        }
        for attr in ["AXTitle", "AXDescription"] {
            if let Some(v) = optional_attribute(raw, attr).ok()? {
                let text = string_value(&v)?;
                if !text.trim().is_empty() && text.trim() != label {
                    return None;
                }
            }
        }
        hit = Some(node.clone());
        Some(true)
    })?;
    match hit {
        Some(node) => Some((node, VisualMethod::AxPress)),
        None => {
            inactive_owner(window).ok()?;
            Some((window.clone(), VisualMethod::WindowEvent))
        }
    }
}

pub(super) fn locate(
    window: &Node,
    title: &str,
    label: &str,
    expected: Option<&str>,
    stopped: &dyn Fn() -> bool,
) -> Result<(Node, VisualTarget), String> {
    let raw = window.0.as_ptr();
    let frame = element_bounds(raw).ok_or(UNAVAILABLE)?;
    let original = geometry(&frame).ok_or(UNAVAILABLE)?;
    if stopped() || Ax.foreground_excluding(window).is_err() {
        return Err(UNAVAILABLE.into());
    }
    let (image, window_id) = preview::identified(window, title).ok_or(
        "Visual matching needs a single visible macOS 14+ window and Screen Recording permission.",
    )?;
    if stopped() {
        return Err(UNAVAILABLE.into());
    }
    let (image, blocks) =
        observe(window, image, label_languages(label, expected), stopped).ok_or(UNAVAILABLE)?;
    if expected.is_some_and(|s| blocks.iter().any(|b| b.text.trim() == s)) {
        return Err("Expected label already visible. Nothing was pressed.".into());
    }
    let text = exact(&blocks, label).ok_or(UNAVAILABLE)?;
    let position = point(text, image.width, image.height, &frame).ok_or(UNAVAILABLE)?;
    let (node, method) = resolve(window, &frame, label, position, stopped).ok_or(UNAVAILABLE)?;
    if stopped() || element_bounds(raw).and_then(|b| geometry(&b)) != Some(original) {
        return Err(UNAVAILABLE.into());
    }
    // An animation, dialog or navigation may have replaced the target while
    // Vision was running. Check again before binding or dispatching a click.
    Ax.foreground_excluding(window)?;
    let (current, id) = preview::identified(window, title).ok_or(UNAVAILABLE)?;
    if stopped() || id != window_id || current.jpeg != image.jpeg {
        return Err(UNAVAILABLE.into());
    }
    let target = VisualTarget {
        method,
        window_id,
        frame: original,
        position,
        role: attribute_string(node.0.as_ptr(), "AXRole").ok_or(UNAVAILABLE)?,
        identifier: attribute_string(node.0.as_ptr(), "AXIdentifier"),
        geometry: geometry(text).ok_or(UNAVAILABLE)?,
        // Fail closed even if the same words move onto a different control.
        region: image.jpeg,
    };
    Ok((node, target))
}

pub(super) fn press(
    node: &Node,
    target: &VisualTarget,
    stopped: &dyn Fn() -> bool,
) -> Result<(), String> {
    if stopped() {
        return Err(UNAVAILABLE.into());
    }
    if target.method == VisualMethod::AxPress {
        return Ax.press(node);
    }
    inactive_owner(node)?;
    let raw = node.0.as_ptr();
    let pid = ax_pid(raw).ok_or(UNAVAILABLE)?;
    let title = copy_attribute(raw, "AXTitle").ok_or(UNAVAILABLE)?;
    string_value(&title).ok_or(UNAVAILABLE)?;
    if element_bounds(raw).and_then(|b| geometry(&b)) != Some(target.frame) || stopped() {
        return Err(UNAVAILABLE.into());
    }
    let [x, y, w, h] = target.frame.map(|v| v as f64);
    let [px, py] = target.position.map(|v| v as f64);
    // SAFETY: synchronous call, title is a checked CFString retained across
    // both phases. Only the validated process and window receive the pair.
    if unsafe { HAVisualWindowClick(pid, target.window_id, title.as_ptr(), x, y, w, h, px, py) }
        == 1
    {
        Ok(())
    } else {
        Err(UNAVAILABLE.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_text_hints_cover_new_status_labels_and_mixed_windows() {
        assert!(label_languages("Calculate", None).is_empty());
        assert_eq!(
            label_languages("开始计算", None),
            ["zh-Hans", "zh-Hant", "en-US"]
        );
        assert_eq!(label_languages("Start", Some("計算完成"))[0], "zh-Hans");
        assert_eq!(label_languages("続ける", None)[0], "ja-JP");
        assert_eq!(label_languages("계산", None)[0], "ko-KR");
    }

    fn sample(confidence: f32) -> MacControlOcrRawTextBlock {
        MacControlOcrRawTextBlock {
            text: "Publish".into(),
            confidence,
            image_bounds: MacControlBounds {
                x: 80.0,
                y: 120.0,
                width: 160.0,
                height: 40.0,
            },
        }
    }

    #[test]
    fn visual_match_requires_one_exact_confident_label() {
        assert!(exact(&[sample(1.0)], "Publish").is_some());
        assert!(exact(&[sample(1.0)], "Pub").is_none());
        assert!(exact(&[sample(0.45)], "Publish").is_none());
        assert!(exact(&[sample(0.98), sample(0.1)], "Publish").is_none());
        assert!(exact(&[sample(f32::NAN)], "Publish").is_none());
    }

    #[test]
    fn visual_center_is_window_local_even_on_a_secondary_retina_display() {
        let frame = MacControlBounds {
            x: -1150.0,
            y: 800.0,
            width: 500.0,
            height: 400.0,
        };
        let mut hit = sample(1.0).image_bounds;
        assert_eq!(point(&hit, 1000, 800, &frame), Some([80, 70]));
        for (x, y) in [
            (80.0, 5.0),
            (-2.0, 300.0),
            (900.0, 380.0),
            (f64::NAN, 340.0),
            (0.0, 790.0),
        ] {
            hit.x = x;
            hit.y = y;
            assert!(point(&hit, 1000, 800, &frame).is_none());
        }
    }
}
