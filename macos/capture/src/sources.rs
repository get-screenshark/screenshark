//! What can be recorded: displays and windows, from ScreenCaptureKit (as the Swift app listed
//! them). Positions are in global points with a top-left origin, as macOS lays out displays.

use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::NSScreen;
use objc2_core_foundation::{CFArray, CFString};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayCopyDisplayMode, CGDisplayIsBuiltin, CGDisplayMode,
    CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowAlpha, kCGWindowNumber,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString};
use objc2_screen_capture_kit::{SCDisplay, SCShareableContent, SCWindow};
use screenshark_core::Rect;

use crate::CaptureError;

/// A display.
#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    pub id: CGDirectDisplayID,
    pub name: String,
    /// In global points.
    pub frame: Rect,
    /// Pixels per point.
    pub scale: f64,
}

/// A window of another app.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub id: u32,
    pub title: String,
    pub app: String,
    pub bundle_id: Option<String>,
    pub pid: i32,
    /// In global points.
    pub frame: Rect,
}

impl Window {
    /// "App — Title", or the app alone.
    pub fn label(&self) -> String {
        if self.title.is_empty() {
            self.app.clone()
        } else {
            format!("{} — {}", self.app, self.title)
        }
    }
}

/// What ScreenCaptureKit offers right now. Fails without Screen Recording permission.
pub(crate) fn shareable(
    exclude_desktop_windows: bool,
) -> Result<Retained<SCShareableContent>, CaptureError> {
    shareable_with(exclude_desktop_windows, true)
}

/// [`shareable`], with the apps that have no window on screen too when `on_screen_only` is
/// `false` (a hidden app's sound is still heard).
pub(crate) fn shareable_with(
    exclude_desktop_windows: bool,
    on_screen_only: bool,
) -> Result<Retained<SCShareableContent>, CaptureError> {
    let (tx, rx) = mpsc::channel();
    let handler = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: ScreenCaptureKit passes a valid object (or nil) for each.
            let result = match unsafe { Retained::retain(content) } {
                Some(c) => Ok(c),
                None => Err(unsafe { error.as_ref() }.map_or_else(
                    || "no shareable content".to_string(),
                    |e| e.localizedDescription().to_string(),
                )),
            };
            let _ = tx.send(result);
        },
    );
    // SAFETY: the handler outlives the call; ScreenCaptureKit calls it once, on its own queue.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            exclude_desktop_windows,
            on_screen_only,
            &handler,
        );
    }
    rx.recv_timeout(Duration::from_secs(10))
        .map_err(|_| CaptureError::Capture("ScreenCaptureKit didn't answer".into()))?
        .map_err(CaptureError::Capture)
}

fn rect(r: objc2_core_foundation::CGRect) -> Rect {
    Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height)
}

/// Pixels per point of a display, from its current mode.
pub fn display_scale(id: CGDirectDisplayID) -> f64 {
    let mode = CGDisplayCopyDisplayMode(id);
    let mode = mode.as_deref();
    let points = CGDisplayMode::width(mode);
    let pixels = CGDisplayMode::pixel_width(mode);
    if points == 0 {
        2.0
    } else {
        pixels as f64 / points as f64
    }
}

/// The names macOS shows for displays ("Built-in Retina Display"), from AppKit on the main
/// thread.
fn display_names() -> Vec<(CGDirectDisplayID, String)> {
    let read = |mtm: MainThreadMarker| {
        NSScreen::screens(mtm)
            .iter()
            .filter_map(|screen| {
                let number = screen
                    .deviceDescription()
                    .objectForKey(&NSString::from_str("NSScreenNumber"))?
                    .downcast::<NSNumber>()
                    .ok()?;
                Some((
                    number.unsignedIntValue(),
                    screen.localizedName().to_string(),
                ))
            })
            .collect()
    };
    match MainThreadMarker::new() {
        Some(mtm) => read(mtm),
        // Off the main thread, ask it (the app's main thread runs its event loop).
        None => {
            let names = std::sync::Mutex::new(Vec::new());
            dispatch2::DispatchQueue::main().exec_sync(|| {
                *names
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    read(MainThreadMarker::new().expect("on the main queue"));
            });
            names
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }
    }
}

fn display(d: &SCDisplay, names: &[(CGDirectDisplayID, String)]) -> Display {
    // SAFETY: plain property reads.
    let (id, frame) = unsafe { (d.displayID(), d.frame()) };
    let name = names
        .iter()
        .find(|(n, _)| *n == id)
        .map(|(_, name)| name.clone())
        .unwrap_or_else(|| {
            if CGDisplayIsBuiltin(id) {
                "Built-in Display".into()
            } else {
                format!("Display {id}")
            }
        });
    Display {
        id,
        name,
        frame: rect(frame),
        scale: display_scale(id),
    }
}

/// The connected displays.
pub fn displays() -> Result<Vec<Display>, CaptureError> {
    let content = shareable(false)?;
    let names = display_names();
    // SAFETY: plain property read.
    Ok(unsafe { content.displays() }
        .iter()
        .map(|d| display(&d, &names))
        .collect())
}

/// Other apps' windows on screen, front to back (as the Swift app filtered them: ordinary
/// windows of a useful size).
pub fn windows() -> Result<Vec<Window>, CaptureError> {
    let content = shareable(true)?;
    let own = std::process::id() as i32;
    // SAFETY: plain property reads.
    let windows = unsafe { content.windows() }
        .iter()
        .filter_map(|w| unsafe { window(&w) })
        .filter(|w| w.pid != own && w.frame.w > 80.0 && w.frame.h > 60.0)
        .collect();
    Ok(match front_to_back() {
        Some(order) => ordered(windows, &order),
        None => windows,
    })
}

/// `windows` in the order of `ids`, without those that aren't in it.
fn ordered(windows: Vec<Window>, ids: &[u32]) -> Vec<Window> {
    let mut placed: Vec<(usize, Window)> = windows
        .into_iter()
        .filter_map(|w| Some((ids.iter().position(|id| *id == w.id)?, w)))
        .collect();
    placed.sort_by_key(|(at, _)| *at);
    placed.into_iter().map(|(_, w)| w).collect()
}

/// The ids of the windows on screen, front to back, less the wholly transparent ones.
/// ScreenCaptureKit promises no order for its windows; the window server's list has one.
fn front_to_back() -> Option<Vec<u32>> {
    let list = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
    )?;
    // SAFETY: the list holds CFDictionaries, toll-free bridged, whose documented keys map to
    // numbers.
    unsafe {
        let list: &CFArray = &list;
        let array = &*(list as *const CFArray).cast::<NSArray<NSDictionary>>();
        let number = |info: &NSDictionary, key: &'static CFString| {
            info.objectForKey(&*(key as *const CFString).cast::<NSString>())
                .and_then(|n| n.downcast::<NSNumber>().ok())
        };
        Some(
            array
                .iter()
                .filter(|w| number(w, kCGWindowAlpha).is_none_or(|a| a.doubleValue() > 0.0))
                .filter_map(|w| Some(number(&w, kCGWindowNumber)?.unsignedIntValue()))
                .collect(),
        )
    }
}

/// SAFETY: `w` is a live SCWindow.
pub(crate) unsafe fn window(w: &SCWindow) -> Option<Window> {
    unsafe {
        if w.windowLayer() != 0 {
            return None;
        }
        let app = w.owningApplication()?;
        Some(Window {
            id: w.windowID(),
            title: w.title().map(|t| t.to_string()).unwrap_or_default(),
            app: app.applicationName().to_string(),
            bundle_id: Some(app.bundleIdentifier().to_string()).filter(|b| !b.is_empty()),
            pid: app.processID(),
            frame: rect(w.frame()),
        })
    }
}

/// Moves window `id` to `frame` (global points), through Accessibility (needs its
/// permission), as the Swift app's window presets did: the app's window whose frame matches is
/// the one moved. `false` if it couldn't be.
pub fn place_window(id: u32, frame: Rect) -> bool {
    use std::ptr::NonNull;

    use objc2_application_services::{AXUIElement, AXValue, AXValueType};
    use objc2_core_foundation::{CFArray, CFRetained, CFString, CGPoint, CGSize};

    use crate::focus::copy;

    if !crate::focus::is_available() {
        return false;
    }
    let Some(target) = windows()
        .ok()
        .and_then(|ws| ws.into_iter().find(|w| w.id == id))
    else {
        return false;
    };
    // SAFETY: Accessibility calls on live elements, with values of the types they name.
    unsafe {
        let app = AXUIElement::new_application(target.pid);
        let Some(list) = copy(&app, "AXWindows").and_then(|l| l.downcast::<CFArray>().ok()) else {
            return false;
        };
        let distance = |e: &AXUIElement| {
            crate::focus::frame(e).map_or(f64::INFINITY, |r| {
                (r.origin.x - target.frame.x).abs()
                    + (r.origin.y - target.frame.y).abs()
                    + (r.size.width - target.frame.w).abs()
                    + (r.size.height - target.frame.h).abs()
            })
        };
        let list = &*(CFRetained::as_ptr(&list).as_ptr() as *const objc2_foundation::NSArray);
        let Some(window) = list
            .iter()
            .filter_map(|w| {
                let e = &*(objc2::rc::Retained::as_ptr(&w) as *const AXUIElement);
                Some(e).filter(|e| distance(e) < f64::INFINITY)
            })
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        else {
            return false;
        };
        let mut size = CGSize::new(frame.w, frame.h);
        let mut origin = CGPoint::new(frame.x, frame.y);
        let (Some(size), Some(origin)) = (
            AXValue::new(AXValueType::CGSize, NonNull::from(&mut size).cast()),
            AXValue::new(AXValueType::CGPoint, NonNull::from(&mut origin).cast()),
        ) else {
            return false;
        };
        window.set_attribute_value(&CFString::from_static_str("AXSize"), &size);
        window.set_attribute_value(&CFString::from_static_str("AXPosition"), &origin);
        true
    }
}

/// The running apps, as (bundle ID, name), for recording only their sound.
pub fn audio_apps() -> Result<Vec<(String, String)>, CaptureError> {
    // The apps in the Dock, as the Swift app listed them (not their helpers and agents, whose
    // sound is recorded with their app's).
    let own = std::process::id() as i32;
    let mut apps: Vec<(String, String)> = objc2_app_kit::NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter(|a| {
            a.activationPolicy() == objc2_app_kit::NSApplicationActivationPolicy::Regular
                && a.processIdentifier() != own
        })
        .filter_map(|a| {
            let id = a.bundleIdentifier()?.to_string();
            let name = a
                .localizedName()
                .map_or_else(|| id.clone(), |n| n.to_string());
            Some((id, name))
        })
        .filter(|(id, _)| !id.is_empty())
        .collect();
    apps.sort_by_key(|(_, name)| name.to_lowercase());
    // One entry per app, however many copies run.
    let mut seen = std::collections::HashSet::new();
    apps.retain(|(id, _)| seen.insert(id.clone()));
    Ok(apps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_go_front_to_back() {
        let window = |id| Window {
            id,
            title: String::new(),
            app: String::new(),
            bundle_id: None,
            pid: 1,
            frame: Rect::new(0.0, 0.0, 100.0, 100.0),
        };
        // 9 isn't on screen.
        let sorted = ordered(
            vec![window(1), window(9), window(2), window(3)],
            &[3, 7, 1, 2],
        );
        assert_eq!(sorted.iter().map(|w| w.id).collect::<Vec<_>>(), [3, 1, 2]);
    }
}
