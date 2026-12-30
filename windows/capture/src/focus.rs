//! Keyboard focus while recording, as the Mac app's focus tracker: the focused element's frame
//! and, in text, the caret, so the editor keeps what's being typed in frame while zoomed in.
//! Windows' accessibility API, UI Automation, answers both, as macOS's does for the Mac app
//! (Chromium and Electron apps build their tree once a client asks); a classic Win32 caret is
//! the fallback for apps whose text UI Automation can't see.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use screenshark_capture::{EventLog, now};
use screenshark_core::Rect;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, SAFEARRAY};
use windows::Win32::System::Ole::{SafeArrayAccessData, SafeArrayDestroy, SafeArrayUnaccessData};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationTextPattern2, IUIAutomationTextRange, TextUnit_Character, UIA_TextPattern2Id,
    UIA_TextPatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{GUITHREADINFO, GetGUIThreadInfo};
use windows_core::{BOOL, Interface};

/// As often as the Mac's tracker looks (15 times a second).
const POLL: Duration = Duration::from_millis(66);
/// How long an app may take to answer before it's skipped (a hung app mustn't stall this).
const TIMEOUT_MS: u32 = 50;

/// Records keyboard focus until stopped.
pub struct FocusTracker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FocusTracker {
    /// Feeds `events` (in points: physical pixels / `scale`); `None` if UI Automation isn't
    /// available.
    pub fn start(events: Arc<EventLog>, scale: f64) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("focus".into())
            .spawn(move || {
                crate::com_init();
                let Some(uia) = automation() else {
                    let _ = ready_tx.send(false);
                    return;
                };
                let _ = ready_tx.send(true);
                run(&uia, &events, scale, &flag);
            })
            .ok()?;
        if !ready_rx.recv().unwrap_or(false) {
            let _ = thread.join();
            return None;
        }
        Some(Self {
            stop,
            thread: Some(thread),
        })
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for FocusTracker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn automation() -> Option<IUIAutomation> {
    // SAFETY: Windows' own COM class, on a thread in the multithreaded apartment.
    unsafe {
        let uia: IUIAutomation =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
        if let Ok(u2) = uia.cast::<IUIAutomation2>() {
            let _ = u2.SetConnectionTimeout(TIMEOUT_MS);
            let _ = u2.SetTransactionTimeout(TIMEOUT_MS);
        }
        Some(uia)
    }
}

fn run(uia: &IUIAutomation, events: &EventLog, scale: f64, stop: &AtomicBool) {
    // SAFETY: no pointers.
    let own = unsafe { GetCurrentProcessId() };
    let to_points = |r: RECT| {
        Rect::new(
            f64::from(r.left) / scale,
            f64::from(r.top) / scale,
            f64::from(r.right - r.left) / scale,
            f64::from(r.bottom - r.top) / scale,
        )
    };
    let mut last: Option<(Option<RECT>, Option<RECT>)> = None;
    while !stop.load(Ordering::Relaxed) {
        let host = now();
        let focus = read_focus(uia, own);
        // A sample only when something moved, as on the Mac (and only once it's recorded).
        if last != Some(focus) && events.focus(host, focus.0.map(to_points), focus.1.map(to_points))
        {
            last = Some(focus);
        }
        std::thread::sleep(POLL);
    }
}

/// The caret and the focused element's frame, in physical desktop pixels (this process is
/// per-monitor DPI aware, so UI Automation answers in them).
fn read_focus(uia: &IUIAutomation, own: u32) -> (Option<RECT>, Option<RECT>) {
    // SAFETY: COM calls on interfaces we hold.
    let Ok(element) = (unsafe { uia.GetFocusedElement() }) else {
        return (win32_caret(), None);
    };
    // SAFETY: as above.
    if unsafe { element.CurrentProcessId() }.is_ok_and(|pid| pid as u32 == own) {
        return (None, None);
    }
    // SAFETY: as above.
    let frame = unsafe { element.CurrentBoundingRectangle() }
        .ok()
        .filter(|r| plausible(r, 10_000));
    (caret(&element).or_else(win32_caret), frame)
}

fn plausible(r: &RECT, max_height: i32) -> bool {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    w >= 0 && h > 0 && h <= max_height && w < 20_000 && !(r.left == 0 && r.top == 0)
}

/// The caret in focused text: where TextPattern2 puts it (Windows 8 and later, and what
/// browsers and Office implement), else the end of the selection.
fn caret(element: &IUIAutomationElement) -> Option<RECT> {
    // SAFETY: COM calls on interfaces we hold.
    unsafe {
        if let Ok(text) =
            element.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id)
        {
            let mut active = BOOL(0);
            if let Ok(range) = text.GetCaretRange(&mut active)
                && let Some(r) = insertion_point(&range)
            {
                return Some(r);
            }
        }
        let text = element
            .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
            .ok()?;
        let selection = text.GetSelection().ok()?;
        let count = selection.Length().ok()?;
        if count < 1 {
            return None;
        }
        insertion_point(&selection.GetElement(count - 1).ok()?)
    }
}

/// A thin rectangle where `range` ends. An empty range often has no rectangles of its own,
/// so the character after it is measured instead.
fn insertion_point(range: &IUIAutomationTextRange) -> Option<RECT> {
    let edge = |r: RECT, at_end: bool| {
        let x = if at_end { r.right } else { r.left };
        RECT {
            left: x,
            top: r.top,
            right: x + (r.right - r.left).clamp(1, 2),
            bottom: r.bottom,
        }
    };
    // SAFETY: COM calls on interfaces we hold; the array is ours to read and free.
    unsafe {
        if let Some(r) = rectangles(range.GetBoundingRectangles().ok()?).last() {
            return Some(edge(*r, true)).filter(|r| plausible(r, 400));
        }
        let next = range.Clone().ok()?;
        next.ExpandToEnclosingUnit(TextUnit_Character).ok()?;
        let r = *rectangles(next.GetBoundingRectangles().ok()?).first()?;
        Some(edge(r, false)).filter(|r| plausible(r, 400))
    }
}

/// UI Automation's rectangles (left, top, width, height doubles), freeing the array.
///
/// # Safety
/// `array` is a SAFEARRAY of doubles from UI Automation, or null.
unsafe fn rectangles(array: *mut SAFEARRAY) -> Vec<RECT> {
    if array.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut data = std::ptr::null_mut();
    // SAFETY: a valid one-dimensional array, accessed and released in pairs.
    unsafe {
        if SafeArrayAccessData(array, &mut data).is_ok() {
            let n = (*array).rgsabound[0].cElements as usize;
            let values = std::slice::from_raw_parts(data as *const f64, n);
            out = values
                .chunks_exact(4)
                .map(|v| RECT {
                    left: v[0].round() as i32,
                    top: v[1].round() as i32,
                    right: (v[0] + v[2]).round() as i32,
                    bottom: (v[1] + v[3]).round() as i32,
                })
                .collect();
            let _ = SafeArrayUnaccessData(array);
        }
        let _ = SafeArrayDestroy(array);
    }
    out
}

/// The caret a classic Win32 app shows (an edit control's), from the foreground thread.
fn win32_caret() -> Option<RECT> {
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` has its size set; the points are locals.
    unsafe {
        GetGUIThreadInfo(0, &mut info).ok()?;
        if info.hwndCaret.is_invalid() {
            return None;
        }
        let r = info.rcCaret;
        let mut top_left = POINT {
            x: r.left,
            y: r.top,
        };
        let mut bottom_right = POINT {
            x: r.right,
            y: r.bottom,
        };
        if !ClientToScreen(info.hwndCaret, &mut top_left).as_bool()
            || !ClientToScreen(info.hwndCaret, &mut bottom_right).as_bool()
        {
            return None;
        }
        let rect = RECT {
            left: top_left.x,
            top: top_left.y,
            right: bottom_right.x.max(top_left.x + 1),
            bottom: bottom_right.y,
        };
        plausible(&rect, 400).then_some(rect)
    }
}
